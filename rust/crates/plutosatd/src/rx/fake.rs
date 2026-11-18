//! A simulated DVB-S2 RX core for host tests and `plutosatd --sim`: the
//! core registers and the axi_dmac are [`MockRegs`] with device-model
//! hooks, the DMA buffer is plain memory. The real driver
//! ([`super::driver`]: [`RxDevice`], one [`super::driver::SlotRx`] per
//! slot) runs on it unchanged.
//!
//! By default it is an RX core 2.1 (two receive slots, register map v2:
//! slot banks at 0x000 / 0x100, shared registers at 0x200, the LLR queue
//! (nothing is decoded until LLRQ_BASE is set), packet header bit 55 the
//! slot, per-slot counters; 8PSK (MODCOD 12..17) and short FECFRAMEs
//! (MODCOD[9], packet header bit 38)); [`FakeRxDevice::set_version`]
//! pretends a 2.0 core (QPSK normal frames only: other codes never decode)
//! or a 1.x one (slot 0 only, an 8-bit register address).
//!
//! The model "receives" the [`FakeSignal`]s on the air (one, more with
//! [`FakeRxDevice::add_signal`]) in real time, each with its own frame
//! clock: a slot tunes to the signal whose decimation (symbol rate) and
//! Gold code match its configuration, the nearest one within its passband;
//! frame sync locks after [`ACQ_FRAMES`] frames (as on the board, whatever
//! MODCOD / pilots it was told); if the code (MODCOD and frame size), pilots and the frequency
//! offset match as well, every frame decodes and its BBFRAME (built once
//! per frame from the signal's transport stream with the real
//! [`BbFramer`], so two slots on the same signal get the same frames)
//! arrives as a DMA packet, otherwise frames fail (LDPC / BCH) like a wrong
//! code rate does. The status registers, BER counters and constellation
//! snapshot follow.
//!
//! The PLS decoder (core >= 1.2) decodes the signal's PLHEADER on every
//! frame while frame sync is locked with the right pilot setting (with the
//! wrong one the board's frame sync predicts the wrong frame length and,
//! without dummy frames, finds no data headers; with the right pilots and
//! another modulation or frame size its search still finds the headers and
//! has them decoded: an 8PSK or short signal names itself to a QPSK probe);
//! [`FakeRxDevice::set_pls_code`] makes it report another code (e.g. an
//! 8PSK MODCOD), [`FakeRxDevice::set_pls_quiet`] decode nothing.
//!
//! [`FakeRxDevice::set_false_locks`] makes the next acquisitions with the
//! right MODCOD and pilots go wrong like RX core 1.3's on a TS of null
//! packets: frame sync locked, every frame failing, no PLS decode, until
//! the slot is restarted.

use super::driver::{LlrqRegion, RxDev, RxDevice, PKT_BYTES, RING_PKTS, RX_SLOTS};
use plutosat_dsp::bbframe::BbFramer;
use plutosat_dsp::dvbs2::gold_init;
use plutosat_dsp::dvbs2::rx::{MODCOD_SHORT, VERSION_8PSK, VERSION_PLS, VERSION_SLOTS};
use plutosat_dsp::modcod::{ts_bitrate, Modcod};
use plutosat_dsp::mpegts::{null_packet, Codec, MuxConfig, Muxer};
use plutosat_dsp::TS_LEN;
use plutosat_hw::dma::reg as dr;
use plutosat_hw::{DmaBuf, MockOp, MockRegs, RegIo};
use plutosat_regs::dvbs2_rx as reg;
use plutosat_regs::dvbs2_rx::slot as sl;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Frames from the start (or the signal's appearance) to frame sync lock.
pub const ACQ_FRAMES: u64 = 3;
/// Physical address the fake DMA buffer pretends to be at.
pub const BUF_PHYS: u64 = 0x3EF0_0000;
/// ... and the LLR queue's region (map3 of a 2.0 device tree).
pub const LLRQ_PHYS: u64 = 0x3E80_0000;

/// Plain memory as a [`RegIo`] region (no access log).
pub struct SimMem {
    words: Mutex<Vec<u32>>,
}

impl SimMem {
    pub fn new(size: usize) -> SimMem {
        SimMem { words: Mutex::new(vec![0; size / 4]) }
    }
}

impl RegIo for SimMem {
    fn read32(&self, off: usize) -> u32 {
        self.words.lock().unwrap()[off / 4]
    }
    fn write32(&self, off: usize, v: u32) {
        self.words.lock().unwrap()[off / 4] = v;
    }
    fn size(&self) -> usize {
        self.words.lock().unwrap().len() * 4
    }
}

/// A [`MockRegs`] whose access log is cleared now and then (a long-running
/// simulation would otherwise grow it without bound).
pub struct Quiet(pub Arc<MockRegs>, std::sync::atomic::AtomicU32);

impl Quiet {
    pub fn new(m: Arc<MockRegs>) -> Quiet {
        Quiet(m, 0.into())
    }
    fn tick(&self) {
        use std::sync::atomic::Ordering;
        if self.1.fetch_add(1, Ordering::Relaxed) >= 50_000 {
            self.1.store(0, Ordering::Relaxed);
            self.0.clear_log();
        }
    }
}

impl RegIo for Quiet {
    fn read32(&self, off: usize) -> u32 {
        self.tick();
        self.0.read32(off)
    }
    fn write32(&self, off: usize, v: u32) {
        self.tick();
        self.0.write32(off, v)
    }
    fn size(&self) -> usize {
        self.0.size()
    }
}

/// Transport stream of the simulated signal.
pub enum TsSource {
    /// A recorded TS, looped, paced at `rate_bps` (null packets fill the
    /// rest of the channel, as a real transmitter does).
    /// `t_last` / `t_off`: the pacing clock continues across restarts of
    /// the core (whose frame clock starts at 0 again).
    File { data: Vec<u8>, pos: usize, rate_bps: f64, sent: u64, t_last: f64, t_off: f64 },
    /// Generated: H.264-like video (SPS/PPS/IDR every 25 frames, not
    /// decodable) and AAC ADTS audio in a constant-rate mux.
    Synth(Box<Synth>),
    /// Only null packets.
    Null,
    /// What the simulated transmitter puts on air (the TX -> RX loop of
    /// `--sim`): its decoded TS packets, null packets when none is waiting.
    Air(Arc<Mutex<VecDeque<[u8; TS_LEN]>>>),
}

pub struct Synth {
    mux: Muxer,
    t90: u64,
    frame: u64,
    audio_t90: f64,
    key_bytes: usize,
    p_bytes: usize,
    audio_bytes: usize,
}

impl Synth {
    pub fn new(rate_bps: f64) -> Synth {
        let cfg = MuxConfig {
            rate_bps,
            video: Some((0x100, Codec::H264)),
            audio: Some((0x101, Codec::Aac)),
            service: Some(("PlutoSAT".into(), "SIM".into())),
            ..Default::default()
        };
        let budget = 0.7 * rate_bps / 8.0; // bytes/s for the media
        let p = (0.8 * budget / 28.0) as usize; // GOP of 25 frames: key = 4 P
        Synth {
            mux: Muxer::new(cfg),
            t90: 0,
            frame: 0,
            audio_t90: 0.0,
            key_bytes: (4 * p).max(64),
            p_bytes: p.max(16),
            audio_bytes: ((0.15 * budget / 46.875) as usize).clamp(16, 400),
        }
    }

    fn video_au(&self, key: bool) -> Vec<u8> {
        let mut au = vec![0, 0, 0, 1, 0x09, 0xF0];
        if key {
            au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xC0, 0x1E, 0x95, 0xA0, 0x50, 0x7C]);
            au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]);
            au.extend_from_slice(&[0, 0, 1, 0x65]);
            au.resize(au.len() + self.key_bytes, 0x55);
        } else {
            au.extend_from_slice(&[0, 0, 1, 0x41]);
            au.resize(au.len() + self.p_bytes, 0x55);
        }
        au
    }

    fn adts(&self) -> Vec<u8> {
        let len = self.audio_bytes + 7;
        let mut f = vec![0xFF, 0xF1, 0x40 | (3 << 2), 0x80 | (len >> 11) as u8, (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC];
        f.resize(len, 0x21);
        f
    }

    /// The next packet of the generated stream.
    pub fn next_packet(&mut self, out: &mut [u8; TS_LEN]) {
        self.next(out)
    }

    fn next(&mut self, out: &mut [u8; TS_LEN]) {
        // keep 0.6 s of media queued ahead of the mux clock
        while self.mux.queued_bytes() < 2_000_000 && self.t90 <= self.mux.now_90k() + 54_000 {
            let key = self.frame.is_multiple_of(25);
            let au = self.video_au(key);
            self.mux.push_video(&au, self.t90 + 3600, Some(self.t90), key);
            while self.audio_t90 < (self.t90 + 3600) as f64 {
                let f = self.adts();
                self.mux.push_audio(&f, self.audio_t90 as u64 + 3600);
                self.audio_t90 += 1024.0 * 90000.0 / 48000.0;
            }
            self.frame += 1;
            self.t90 += 3600;
        }
        let mut v = Vec::with_capacity(TS_LEN);
        self.mux.fill(1, &mut v);
        out.copy_from_slice(&v);
    }
}

impl TsSource {
    /// A TS file, paced by its PCRs (or at `default_rate` without PCR).
    pub fn file(data: Vec<u8>, default_rate: f64) -> TsSource {
        let n = data.len() / TS_LEN * TS_LEN;
        let mut data = data;
        data.truncate(n);
        let rate = pcr_rate(&data).unwrap_or(default_rate);
        TsSource::File { data, pos: 0, rate_bps: rate, sent: 0, t_last: 0.0, t_off: 0.0 }
    }

    /// A frame went by (at media time `t`) that no receiver decoded (not in
    /// sync, still acquiring, LDPC failed): what the transmitter had on air
    /// is gone, it does not wait for the receiver (else the loop of `--sim`
    /// would delay the downlink by everything sent before the receiver
    /// locked, and a file would play late).
    fn missed(&mut self, t: f64) {
        match self {
            TsSource::Air(q) => q.lock().unwrap().clear(),
            TsSource::File { data, pos, rate_bps, sent, t_last, t_off } => {
                if t + *t_off < *t_last {
                    *t_off = *t_last - t;
                }
                let t = t + *t_off;
                *t_last = t;
                let allowed = (t * *rate_bps / (8.0 * TS_LEN as f64)) as u64;
                if !data.is_empty() && *sent < allowed {
                    let n = data.len() / TS_LEN;
                    *pos = (*pos + ((allowed - *sent) as usize % n) * TS_LEN) % data.len();
                    *sent = allowed;
                }
            }
            _ => {}
        }
    }

    /// The packet at media time `t` (s).
    fn next(&mut self, t: f64, out: &mut [u8; TS_LEN]) {
        match self {
            TsSource::File { data, pos, rate_bps, sent, t_last, t_off } => {
                // the core restarted (its media time went back): carry on
                // from where the file was, else only null packets would go
                // out until the new clock caught up with `sent`
                if t + *t_off < *t_last {
                    *t_off = *t_last - t;
                }
                let t = t + *t_off;
                *t_last = t;
                let allowed = (t * *rate_bps / (8.0 * TS_LEN as f64)) as u64;
                if *sent < allowed && !data.is_empty() {
                    out.copy_from_slice(&data[*pos..*pos + TS_LEN]);
                    *pos = (*pos + TS_LEN) % data.len();
                    *sent += 1;
                } else {
                    *out = null_packet();
                }
            }
            TsSource::Synth(s) => s.next(out),
            TsSource::Null => *out = null_packet(),
            TsSource::Air(q) => *out = q.lock().unwrap().pop_front().unwrap_or_else(null_packet),
        }
    }
}

/// Bit rate of a TS from its first and last PCR (any PID).
pub fn pcr_rate(ts: &[u8]) -> Option<f64> {
    let mut first: Option<(usize, u64)> = None;
    let mut last: Option<(usize, u64)> = None;
    for (i, p) in ts.chunks_exact(TS_LEN).enumerate() {
        if let Ok(pk) = plutosat_dsp::mpegts::Packet::parse(p) {
            if let Some(pcr) = pk.af.and_then(|a| a.pcr) {
                if first.is_none() {
                    first = Some((i, pcr));
                } else if first.is_some_and(|f| pcr > f.1) {
                    last = Some((i, pcr));
                }
            }
        }
    }
    let ((i0, p0), (i1, p1)) = (first?, last?);
    let bits = ((i1 - i0) * TS_LEN * 8) as f64;
    let secs = (p1 - p0) as f64 / 27e6;
    (secs > 0.0).then(|| bits / secs)
}

/// The simulated signal.
pub struct FakeSignal {
    /// The code (MODCOD and frame size).
    pub modcod: Modcod,
    pub pilots: bool,
    pub sym_rate: f64,
    pub gold: u32,
    pub offset_hz: f64,
    pub esn0_db: f64,
    pub adc_rate: f64,
    pub ts: TsSource,
}

impl FakeSignal {
    pub fn useful_rate(&self) -> f64 {
        ts_bitrate(self.modcod, self.pilots, self.sym_rate)
    }

    fn frame_s(&self) -> f64 {
        self.modcod.plframe_symbols(self.pilots) as f64 / self.sym_rate
    }
}

/// A signal on the simulated air: its own frame clock (frames go by
/// whether or not a slot receives them) and BBFRAME builder.
struct Air {
    sig: FakeSignal,
    t0: Instant,
    /// Frames gone by.
    k: u64,
    /// Bumped when the signal is replaced or comes back: slots acquire anew.
    gen: u64,
    framer: Option<BbFramer>,
}

impl Air {
    fn new(sig: FakeSignal) -> Air {
        Air { sig, t0: Instant::now(), k: 0, gen: 0, framer: None }
    }

    /// The signal changes (or comes back): a new frame clock.
    fn restart(&mut self) {
        self.t0 = Instant::now();
        self.k = 0;
        self.gen += 1;
        self.framer = None;
    }
}

#[derive(Default, Clone, Copy)]
struct Counters {
    fs_found: u32,
    fs_lost: u32,
    frames: u32,
    ldpc_frames: u32,
    ldpc_failed: u32,
    pkt_dropped: u32,
    bch_corrected: u32,
    bch_failed: u32,
    raw_err: u32,
    raw_bits: u32,
    bch_biterr: u32,
}

/// One receive slot of the simulated core (2.0: two; 1.x: slot 0).
#[derive(Default)]
struct SlotSim {
    // the slot's configuration as written
    enabled: bool,
    modcod_reg: u32,
    gold_xa: u32,
    ddc_cfg: u32,
    ddc_cic: u32,
    ddc_finc: u32,
    /// The signal it is tuned to (index, generation) and its frames seen
    /// since the acquisition started.
    tuned: Option<(usize, u64)>,
    acq: u64,
    locked: bool,
    c: Counters,
    count: u16,
    ber_acc: f64,
    // PLS decoder
    pls_last: u32,
    pls_data: u32,
    pls_n: u16,
    pls_data_n: u16,
    pls_seen: u32,
    /// The current acquisition locked falsely.
    bad: bool,
}

impl SlotSim {
    /// The configured code, if the core (`version`) receives it.
    fn cfg_modcod(&self, version: u32) -> Option<Modcod> {
        let m = Modcod::from_code(self.modcod_reg & 0x1F, self.modcod_reg & MODCOD_SHORT != 0 && version >= VERSION_8PSK)?;
        plutosat_dsp::dvbs2::rx::core_receives(version, m).then_some(m)
    }
    fn cfg_pilots(&self) -> bool {
        (self.modcod_reg >> 8) & 1 != 0
    }

    /// The slot's soft reset: counters and state restart.
    fn reset(&mut self) {
        self.c = Counters::default();
        (self.pls_last, self.pls_data, self.pls_n, self.pls_data_n, self.pls_seen) = (0, 0, 0, 0, 0);
        self.enabled = false;
        self.locked = false;
        self.bad = false;
        self.tuned = None;
        self.acq = 0;
    }

    fn enable(&mut self, en: bool) {
        if en && !self.enabled {
            self.tuned = None;
            self.acq = 0;
        }
        if !en {
            self.locked = false;
        }
        self.enabled = en;
    }
}

struct State {
    /// The signals on the air: the receiver's own (0), more with
    /// [`FakeRxDevice::add_signal`].
    air: Vec<Air>,
    /// Signal 0 of its own while the transmitter's is looped in.
    base: Option<FakeSignal>,
    present: bool,
    slots: [SlotSim; RX_SLOTS],
    version: u32,
    // the LLR queue (2.0)
    llrq_base: u32,
    llrq_cfg: u32,
    llrq_frames: u32,
    // DMA
    dmac_on: bool,
    next_id: u32,
    pending: VecDeque<(u32, u64)>,
    done_mask: u32,
    buf: DmaBuf<Arc<SimMem>>,
    // constellation
    snap_at: Option<Instant>,
    snap_slot: usize,
    snap_addr: u32,
    rng: u64,
    pkt: Vec<u8>,
    /// The BBFRAME of the signal's current frame.
    bb: Vec<u8>,
    pls_code: Option<u32>,
    /// The PLS decoder decodes no header (a signal below its confidence).
    pls_quiet: bool,
    /// Acquisitions of the right code still to go wrong.
    false_locks: u32,
    /// The simulated LNB's drift moves every signal.
    lnb: Option<Arc<crate::beacon::sim::SimLnb>>,
}

fn erfc(x: f64) -> f64 {
    // Abramowitz & Stegun 7.1.26
    let t = 1.0 / (1.0 + 0.3275911 * x.abs());
    let y = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let e = y * (-x * x).exp();
    if x >= 0.0 {
        e
    } else {
        2.0 - e
    }
}

impl State {
    fn v2(&self) -> bool {
        self.version >= VERSION_SLOTS
    }

    fn nslots(&self) -> usize {
        if self.v2() {
            RX_SLOTS
        } else {
            1
        }
    }

    fn rand(&mut self) -> f64 {
        // xorshift64*, uniform in [0, 1)
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.rand().max(1e-12), self.rand());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }

    /// The offset the slot's DDC removes, Hz.
    fn slot_offset(&self, s: usize, adc_rate: f64) -> f64 {
        -(self.slots[s].ddc_finc as i32 as f64) / 4294967296.0 * adc_rate
    }

    fn freq_err_hz(&self, s: usize, j: usize) -> f64 {
        let a = &self.air[j].sig;
        let lnb = self.lnb.as_ref().map(|l| l.shift_now()).unwrap_or(0.0);
        a.offset_hz + lnb - self.slot_offset(s, a.adc_rate)
    }

    /// The signal slot `s` can lock to: its decimation (symbol rate) and
    /// Gold code match, and it is within the slot's passband (the nearest
    /// one). Like the PL core, whose coherent frame-type decision follows
    /// the received frames, it locks whatever MODCOD and pilot setting it
    /// was told.
    fn tune(&self, s: usize) -> Option<usize> {
        let x = &self.slots[s];
        if !(self.present && x.enabled) {
            return None;
        }
        // total decimation R x D: DDC_CFG[5:0] = D, DDC_CIC[5:0] = R (0 / 1: no CIC)
        let dec = (x.ddc_cic & 0x3F).max(1) * (x.ddc_cfg & 0x3F);
        (0..self.air.len())
            .filter(|&j| {
                let a = &self.air[j].sig;
                dec == (a.adc_rate / (2.0 * a.sym_rate)).round() as u32
                    && x.gold_xa == gold_init(a.gold).0
                    && self.freq_err_hz(s, j).abs() < 0.5 * a.sym_rate
            })
            .min_by(|&a, &b| self.freq_err_hz(s, a).abs().total_cmp(&self.freq_err_hz(s, b).abs()))
    }

    /// Frames of signal `j` decode in slot `s`: everything matches.
    fn decode_ok(&self, s: usize, j: usize) -> bool {
        let (x, a) = (&self.slots[s], &self.air[j].sig);
        x.cfg_modcod(self.version) == Some(a.modcod) && x.cfg_pilots() == a.pilots && self.freq_err_hz(s, j).abs() < 0.05 * a.sym_rate
    }

    /// Produce the frames due by now, of every signal, for every slot
    /// tuned to it.
    fn advance(&mut self) {
        // slots that lost their signal (retuned, gone, replaced)
        for s in 0..self.nslots() {
            let t = self.tune(s).map(|j| (j, self.air[j].gen));
            let x = &mut self.slots[s];
            if x.tuned != t {
                if x.locked {
                    x.locked = false;
                    x.c.fs_lost += 1;
                }
                x.tuned = t;
                x.acq = 0;
            }
        }
        for j in 0..self.air.len() {
            let a = &mut self.air[j];
            let due = (a.t0.elapsed().as_secs_f64() / a.sig.frame_s()) as u64;
            // at most 64 frames per call (after a long pause the rest is skipped)
            if due > a.k + 64 {
                a.k = due - 64;
                let t = a.k as f64 * a.sig.frame_s();
                a.sig.ts.missed(t);
            }
            while self.air[j].k < due {
                self.air[j].k += 1;
                self.air_frame(j);
            }
        }
    }

    /// One frame of signal `j` goes by.
    fn air_frame(&mut self, j: usize) {
        let mut rx = [None; RX_SLOTS];
        #[allow(clippy::needless_range_loop)]
        for s in 0..self.nslots() {
            if self.slots[s].tuned.map(|t| t.0) != Some(j) {
                continue;
            }
            let right = self.decode_ok(s, j);
            let x = &mut self.slots[s];
            x.acq += 1;
            if x.acq <= ACQ_FRAMES {
                continue;
            }
            if !x.locked {
                x.locked = true;
                x.c.fs_found += 1;
                x.bad = right && self.false_locks > 0;
                self.false_locks -= x.bad as u32;
            }
            rx[s] = Some(right && !x.bad);
        }
        // the BBFRAME, if a slot decodes it: else what was on air is gone
        // (the transmitter does not wait for the receiver: else the loop of
        // `--sim` would delay the downlink by everything sent before the
        // receiver locked)
        let decoded = rx.contains(&Some(true)) && !(self.v2() && self.llrq_base == 0);
        let a = &mut self.air[j];
        let t = a.k as f64 * a.sig.frame_s();
        if decoded {
            let m = a.sig.modcod;
            let framer = a.framer.get_or_insert_with(|| BbFramer::new(m, 0.35));
            let mut bb = std::mem::take(&mut self.bb);
            bb.clear();
            bb.resize(m.kbch_bytes(), 0);
            let sig = &mut a.sig;
            framer.build(|p| { sig.ts.next(t, p); true }, &mut bb);
            self.bb = bb;
        } else {
            a.sig.ts.missed(t);
        }
        for (s, r) in rx.iter().enumerate() {
            if let Some(ok) = *r {
                self.frame(s, j, ok);
                self.pls_decode(s, j);
            }
        }
    }

    /// The PLS decoder of slot `s` sees this frame's header (frame sync
    /// locked; with the wrong pilot setting the board's frame sync predicts
    /// the wrong frame length and, without dummy frames, finds no data
    /// headers).
    fn pls_decode(&mut self, s: usize, j: usize) {
        let sig = &self.air[j].sig;
        let x = &self.slots[s];
        if self.version < VERSION_PLS || x.cfg_pilots() != sig.pilots || x.bad || self.pls_quiet {
            return;
        }
        use plutosat_dsp::dvbs2::rx::{PLS_CARRIER, PLS_CONF, PLS_SHORT, PLS_VALID};
        let code = self.pls_code.unwrap_or(sig.modcod.modcod() | (sig.pilots as u32) << 8 | (sig.modcod.short() as u32) << 9);
        let car = if self.decode_ok(s, j) { PLS_CARRIER } else { 0 };
        let x = &mut self.slots[s];
        x.pls_n = x.pls_n.wrapping_add(1);
        x.pls_last = code | PLS_CONF | car | PLS_VALID | (x.pls_n as u32) << 16;
        if code & PLS_SHORT == 0 {
            x.pls_seen |= 1 << (code & 31);
        }
        if code & 31 != 0 {
            x.pls_data_n = x.pls_data_n.wrapping_add(1);
            x.pls_data = code | PLS_CONF | car | PLS_VALID | (x.pls_data_n as u32) << 16;
        }
    }

    /// A frame demodulated by slot `s`: decoded (`ok`: the BBFRAME in
    /// `self.bb`) or failed, to the DMA.
    fn frame(&mut self, s: usize, j: usize, ok: bool) {
        let Some(m) = self.slots[s].cfg_modcod(self.version) else { return };
        self.slots[s].c.frames += 1;
        // core 2.0 without LLRQ_BASE: the queue is off, nothing is decoded
        if self.v2() && self.llrq_base == 0 {
            return;
        }
        let esn0 = self.air[j].sig.esn0_db;
        let pilots = self.slots[s].cfg_pilots();
        let v2 = self.v2();
        let kb = m.kbch_bytes();
        self.pkt.clear();
        self.pkt.resize(8 + kb, 0);
        let x = &mut self.slots[s];
        if ok {
            x.c.ldpc_frames += 1;
            let ber = 0.5 * erfc((10f64.powf(esn0 / 10.0) / 2.0).sqrt());
            x.ber_acc += ber * m.kldpc() as f64;
            let e = x.ber_acc.floor();
            x.ber_acc -= e;
            x.c.raw_err = x.c.raw_err.wrapping_add(e as u32);
            x.c.raw_bits = x.c.raw_bits.wrapping_add(m.kldpc());
            self.pkt[8..].copy_from_slice(&self.bb[..kb]);
        } else {
            x.c.ldpc_failed += 1;
            x.c.bch_failed += 1;
        }
        let slot_bit = if v2 { s as u64 } else { 0 };
        let h: u64 = kb as u64
            | (x.count as u64) << 16
            | (m.modcod() as u64) << 32
            | (pilots as u64) << 37
            | (m.short() as u64) << 38
            | (if ok { 5 } else { 50 }) << 40
            | (ok as u64) << 48
            | (ok as u64) << 49
            | slot_bit << 55
            | 0xB5 << 56;
        x.count = x.count.wrapping_add(1);
        if v2 {
            self.llrq_frames = self.llrq_frames.wrapping_add(1);
        }
        self.pkt[..8].copy_from_slice(&h.to_le_bytes());
        if !self.dma() {
            self.slots[s].c.pkt_dropped += 1;
        }
    }

    /// `self.pkt` to the next queued DMA transfer; false: none queued.
    fn dma(&mut self) -> bool {
        let (true, Some((id, dest))) = (self.dmac_on, self.pending.pop_front()) else { return false };
        let off = (dest - BUF_PHYS) as usize;
        let n = self.pkt.len().div_ceil(8) * 8;
        self.pkt.resize(n, 0);
        if off + n <= self.buf.len() {
            self.buf.copy_in(off, &self.pkt);
        }
        self.done_mask |= 1 << id;
        true
    }

    fn snap_status(&self) -> u32 {
        let sr = self.slots[self.snap_slot].tuned.map(|t| self.air[t.0].sig.sym_rate).unwrap_or(1e6);
        match self.snap_at {
            None => 0,
            Some(t) if t.elapsed().as_secs_f64() < 1024.0 / sr => 1,
            Some(_) => 2,
        }
    }

    fn snap_point(&mut self) -> u32 {
        self.snap_addr = (self.snap_addr + 1) % 1024;
        let a = 4096.0;
        let s = self.snap_slot;
        let esn0 = self.slots[s].tuned.map(|t| self.air[t.0].sig.esn0_db).unwrap_or(-3.0);
        let psk8 = self.slots[s].tuned.is_some_and(|t| self.air[t.0].sig.modcod.psk8());
        let (i, q) = if self.slots[s].locked {
            let n = a / 10f64.powf(esn0 / 20.0);
            let (si, sq) = if psk8 {
                // radius a sqrt2 (as QPSK's), phases k pi / 4
                let ph = (self.rand() * 8.0).floor() * std::f64::consts::FRAC_PI_4;
                (a * std::f64::consts::SQRT_2 * ph.cos(), a * std::f64::consts::SQRT_2 * ph.sin())
            } else {
                (if self.rand() < 0.5 { a } else { -a }, if self.rand() < 0.5 { a } else { -a })
            };
            (si + n * self.gauss(), sq + n * self.gauss())
        } else {
            let ph = self.rand() * std::f64::consts::TAU;
            let r = a * 1.41 * (0.7 + 0.6 * self.rand());
            (r * ph.cos(), r * ph.sin())
        };
        let c = |x: f64| x.round().clamp(-32768.0, 32767.0) as i16 as u16 as u32;
        c(i) | c(q) << 16
    }

    /// Bank register `rel` of slot `s`.
    fn slot_read(&mut self, s: usize, rel: usize) -> Option<u32> {
        let r = |x: plutosat_regs::Reg| x.offset;
        let t = self.slots[s].tuned.map(|t| t.0);
        let x = &self.slots[s];
        Some(match rel {
            o if o == r(sl::VERSION) => self.version,
            o if o == r(sl::ID) => reg::CORE.id_value,
            o if o == r(sl::CTRL) => x.enabled as u32,
            o if o == r(sl::FS_STATE) => {
                if x.locked {
                    2
                } else if t.is_some() {
                    1
                } else {
                    0
                }
            }
            o if o == r(sl::FS_FOUND) => x.c.fs_found,
            o if o == r(sl::FS_LOST) => x.c.fs_lost,
            o if o == r(sl::FS_FLYWHEEL) => 0,
            o if o == r(sl::FREQ) => match (x.locked, t) {
                (true, Some(j)) => (self.freq_err_hz(s, j) / self.air[j].sig.sym_rate * 4294967296.0) as i64 as u32,
                _ => 0,
            },
            o if o == r(sl::AMP) || o == r(sl::ENERGY) => {
                let amp = 5793.0f64;
                let snr = match (x.locked, t) {
                    (true, Some(j)) => self.air[j].sig.esn0_db,
                    _ => -3.0,
                };
                if o == r(sl::AMP) {
                    amp as u32
                } else {
                    (amp * amp * (1.0 + 10f64.powf(-snr / 10.0)) / 16.0) as u32
                }
            }
            o if o == r(sl::AGC_GAIN) => 5324,
            o if o == r(sl::FRAMES) => x.c.frames,
            o if o == r(sl::LDPC_FRAMES) => x.c.ldpc_frames,
            o if o == r(sl::LDPC_FAILED) => x.c.ldpc_failed,
            o if o == r(sl::PKT_DROPPED) => x.c.pkt_dropped,
            o if o == r(sl::PKT_SENT) => x.c.frames - x.c.pkt_dropped,
            o if o == r(sl::BCH) => x.c.bch_corrected | x.c.bch_failed << 16,
            o if o == r(sl::RAW_ERR) => x.c.raw_err,
            o if o == r(sl::RAW_BITS) => x.c.raw_bits,
            o if o == r(sl::BCH_BITERR) => x.c.bch_biterr,
            o if o == r(sl::CARRIER_ACQ) => x.c.fs_found,
            o if o == r(sl::PLS_LAST) && self.version >= VERSION_PLS => x.pls_last,
            o if o == r(sl::PLS_DATA) && self.version >= VERSION_PLS => x.pls_data,
            o if o == r(sl::PLS_FREQ) => 0,
            o if o == r(sl::PLS_SEEN) && self.version >= VERSION_PLS => x.pls_seen,
            o if o == r(sl::LLRQ_DROPPED) && self.v2() => 0,
            o if o == r(sl::SNAP_CTRL) => self.snap_status() | (self.snap_slot as u32) << 3,
            o if o == r(sl::SNAP_DATA) => self.snap_point(),
            _ => return None,
        })
    }

    fn reg_read(&mut self, off: usize) -> Option<u32> {
        self.advance();
        if !self.v2() {
            // 1.x: an 8-bit register address (0x1xx, 0x2xx alias slot 0)
            return self.slot_read(0, off & 0xFF);
        }
        match off >> 8 {
            s @ 0..=1 => self.slot_read(s, off & 0xFF),
            2 => Some(match off {
                o if o == reg::VERSION.offset => self.version,
                o if o == reg::ID.offset => reg::CORE.id_value,
                o if o == reg::CTRL.offset => (0..RX_SLOTS).map(|s| (self.slots[s].enabled as u32) << (8 + s)).sum(),
                o if o == reg::SNAP_CTRL.offset => self.snap_status() | (self.snap_slot as u32) << 3,
                o if o == reg::SNAP_DATA.offset => self.snap_point(),
                o if o == reg::LLRQ_BASE.offset => self.llrq_base,
                o if o == reg::LLRQ_CFG.offset => self.llrq_cfg,
                o if o == reg::LLRQ_STAT.offset => (self.llrq_frames << 16) | (((self.llrq_frames > 0) as u32) << 8),
                o if o == reg::LLRQ_DROPPED.offset || o == reg::LLRQ_AXI_ERR.offset => 0,
                _ => return None,
            }),
            _ => None,
        }
    }

    fn slot_write(&mut self, s: usize, rel: usize, v: u32) {
        let r = |x: plutosat_regs::Reg| x.offset;
        let x = &mut self.slots[s];
        match rel {
            o if o == r(sl::CTRL) => {
                if v & sl::ctrl::RESET.mask() != 0 {
                    x.reset();
                }
                x.enable(v & sl::ctrl::ENABLE.mask() != 0);
            }
            o if o == r(sl::MODCOD) => x.modcod_reg = v,
            o if o == r(sl::GOLD_XA) => x.gold_xa = v,
            o if o == r(sl::DDC_CFG) => x.ddc_cfg = v,
            o if o == r(sl::DDC_CIC) => x.ddc_cic = v,
            o if o == r(sl::DDC_FINC) => x.ddc_finc = v,
            o if o == r(sl::PLS_SEEN) => x.pls_seen &= !v,
            o if o == r(sl::SNAP_CTRL) => {
                if v & 1 != 0 {
                    self.snap_at = Some(Instant::now());
                    self.snap_slot = s;
                }
            }
            o if o == r(sl::SNAP_ADDR) => self.snap_addr = v,
            _ => {}
        }
    }

    fn reg_write(&mut self, off: usize, v: u32) {
        self.advance();
        if !self.v2() {
            return self.slot_write(0, off & 0xFF, v);
        }
        match off >> 8 {
            s @ 0..=1 => self.slot_write(s, off & 0xFF, v),
            2 => match off {
                o if o == reg::CTRL.offset => {
                    if v & reg::ctrl::RESET.mask() != 0 {
                        // the whole receiver
                        for x in &mut self.slots {
                            x.reset();
                        }
                        self.llrq_frames = 0;
                    }
                    let en = reg::ctrl::SLOT_EN.get(v);
                    for (s, x) in self.slots.iter_mut().enumerate() {
                        x.enable(en >> s & 1 != 0);
                    }
                }
                o if o == reg::SNAP_CTRL.offset => {
                    if v & 1 != 0 {
                        self.snap_at = Some(Instant::now());
                        self.snap_slot = reg::snap_ctrl::SLOT.get(v) as usize;
                    }
                }
                o if o == reg::SNAP_ADDR.offset => self.snap_addr = v,
                o if o == reg::LLRQ_BASE.offset => self.llrq_base = v & reg::llrq_base::BASE.mask(),
                o if o == reg::LLRQ_CFG.offset => self.llrq_cfg = v,
                _ => {}
            },
            _ => {}
        }
    }
}

pub type FakeDev = RxDev<Quiet, Quiet, Arc<SimMem>>;
pub type FakeDevice = RxDevice<Quiet, Quiet, Arc<SimMem>>;

/// The simulated device: open it like the board's `dvbs2-rx`.
#[derive(Clone)]
pub struct FakeRxDevice {
    state: Arc<Mutex<State>>,
    regs: Arc<MockRegs>,
    dmac: Arc<MockRegs>,
    buf: Arc<SimMem>,
    /// The LLR queue's region the device tree gives (map3; None: a 1.x
    /// device tree).
    llrq: Arc<Mutex<Option<LlrqRegion>>>,
    /// The shared device of the slots ([`FakeRxDevice::device`]).
    device: Arc<Mutex<Option<Arc<FakeDevice>>>>,
    /// Pretend another process holds the core.
    pub busy: Arc<std::sync::atomic::AtomicBool>,
}

/// What opening the simulated core needs (no reference back to the
/// [`FakeDevice`], which holds this).
#[derive(Clone)]
struct FakeOpener {
    regs: Arc<MockRegs>,
    dmac: Arc<MockRegs>,
    buf: Arc<SimMem>,
    llrq: Arc<Mutex<Option<LlrqRegion>>>,
    busy: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeOpener {
    fn open(&self) -> Result<FakeDev, String> {
        if self.busy.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("dvbs2-rx is in use by another process (simulated)".into());
        }
        let q = *self.llrq.lock().unwrap();
        RxDev::new(Quiet::new(self.regs.clone()), Quiet::new(self.dmac.clone()), self.buf.clone(), BUF_PHYS, q, None)
    }
}

impl FakeRxDevice {
    /// A core of [`reg::CORE`]'s version (2.0: two slots) receiving `sig`.
    pub fn new(sig: FakeSignal) -> FakeRxDevice {
        let buf = Arc::new(SimMem::new(RING_PKTS * PKT_BYTES));
        let state = Arc::new(Mutex::new(State {
            air: vec![Air::new(sig)],
            base: None,
            present: true,
            slots: Default::default(),
            version: VERSION_8PSK,
            llrq_base: 0,
            llrq_cfg: reg::LLRQ_CFG.reset.unwrap_or(0),
            llrq_frames: 0,
            dmac_on: false,
            next_id: 0,
            pending: VecDeque::new(),
            done_mask: 0,
            buf: DmaBuf::new(buf.clone(), BUF_PHYS),
            snap_at: None,
            snap_slot: 0,
            snap_addr: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
            pkt: Vec::with_capacity(PKT_BYTES),
            bb: Vec::with_capacity(PKT_BYTES),
            pls_code: None,
            pls_quiet: false,
            false_locks: 0,
            lnb: None,
        }));
        let st = state.clone();
        let regs = Arc::new(MockRegs::with_hook(reg::CORE.size, move |w, op| {
            let mut s = st.lock().unwrap();
            match op {
                MockOp::Read(off, _) => {
                    if let Some(v) = s.reg_read(off) {
                        w[off / 4] = v;
                    }
                }
                MockOp::Write(off, v) => s.reg_write(off, v),
            }
        }));
        let st = state.clone();
        let dmac = Arc::new(MockRegs::with_hook(0x1000, move |w, op| {
            let mut s = st.lock().unwrap();
            match op {
                MockOp::Write(dr::CONTROL, v) => {
                    s.dmac_on = v & 1 != 0;
                    if !s.dmac_on {
                        s.pending.clear();
                    }
                }
                MockOp::Write(dr::TRANSFER_SUBMIT, v) if v & 1 != 0 => {
                    let id = s.next_id;
                    s.pending.push_back((id, w[dr::DEST_ADDRESS / 4] as u64));
                    s.done_mask &= !(1 << id);
                    s.next_id = (id + 1) % 4;
                    w[dr::TRANSFER_SUBMIT / 4] = 0;
                }
                MockOp::Read(dr::TRANSFER_ID, _) => w[dr::TRANSFER_ID / 4] = s.next_id,
                MockOp::Read(dr::TRANSFER_SUBMIT, _) => w[dr::TRANSFER_SUBMIT / 4] = (s.pending.len() >= 4) as u32,
                MockOp::Read(dr::TRANSFER_DONE, _) => {
                    s.advance();
                    w[dr::TRANSFER_DONE / 4] = s.done_mask;
                }
                _ => {}
            }
        }));
        dmac.poke(dr::IDENTIFICATION, dr::IDENT);
        FakeRxDevice {
            state,
            regs,
            dmac,
            buf,
            llrq: Arc::new(Mutex::new(Some(LlrqRegion { addr: LLRQ_PHYS, size: reg::LLRQ_BYTES as usize }))),
            device: Arc::new(Mutex::new(None)),
            busy: Arc::new(false.into()),
        }
    }

    fn opener(&self) -> FakeOpener {
        FakeOpener { regs: self.regs.clone(), dmac: self.dmac.clone(), buf: self.buf.clone(), llrq: self.llrq.clone(), busy: self.busy.clone() }
    }

    /// Open the core (as the board's [`super::driver::open_board`]).
    pub fn open(&self) -> Result<FakeDev, String> {
        self.opener().open()
    }

    /// The device the slots share (one per simulated core).
    pub fn device(&self) -> Arc<FakeDevice> {
        let mut d = self.device.lock().unwrap();
        d.get_or_insert_with(|| {
            let o = self.opener();
            RxDevice::new(move || o.open())
        })
        .clone()
    }

    /// Another signal on the air (e.g. for slot 1); returns its index.
    pub fn add_signal(&self, sig: FakeSignal) -> usize {
        let mut s = self.state.lock().unwrap();
        s.air.push(Air::new(sig));
        s.air.len() - 1
    }

    /// Switch the signals on / off (they are re-acquired when they come back).
    pub fn set_present(&self, on: bool) {
        let mut s = self.state.lock().unwrap();
        if on && !s.present {
            for a in &mut s.air {
                a.gen += 1;
            }
        }
        s.present = on;
    }

    /// The simulated transmitter's signal replaces the receiver's own
    /// (signal 0; or changes); it is acquired anew.
    pub fn loop_on(&self, sig: FakeSignal) {
        let mut s = self.state.lock().unwrap();
        let old = std::mem::replace(&mut s.air[0].sig, sig);
        if s.base.is_none() {
            s.base = Some(old);
        }
        s.air[0].restart();
    }

    /// The transmitter stopped: the receiver's own signal again.
    pub fn loop_off(&self) {
        let mut s = self.state.lock().unwrap();
        if let Some(b) = s.base.take() {
            s.air[0].sig = b;
            s.air[0].restart();
        }
    }

    /// Whether the transmitter's signal is looped in.
    pub fn looped(&self) -> bool {
        self.state.lock().unwrap().base.is_some()
    }

    /// Change the simulated signal's MODCOD / pilots.
    pub fn set_modcod(&self, m: Modcod, pilots: bool) {
        self.set_modcod_of(0, m, pilots)
    }

    /// The same for signal `j` (of [`FakeRxDevice::add_signal`]); a new
    /// frame length (8PSK, short frames) starts a new frame clock (the
    /// slots acquire anew).
    pub fn set_modcod_of(&self, j: usize, m: Modcod, pilots: bool) {
        let mut s = self.state.lock().unwrap();
        let a = &mut s.air[j];
        let new_len = a.sig.modcod.plframe_symbols(a.sig.pilots) != m.plframe_symbols(pilots);
        a.sig.modcod = m;
        a.sig.pilots = pilots;
        a.framer = None;
        if new_len {
            a.restart();
        }
    }

    /// Pretend a core of this VERSION (before [`FakeRxDevice::open`]); below
    /// 1.2 it has no PLS decoder (its registers read 0), below 2.0 one slot.
    /// Every signal drifts as the simulated LNB says.
    pub fn set_lnb(&self, lnb: Arc<crate::beacon::sim::SimLnb>) {
        self.state.lock().unwrap().lnb = Some(lnb);
    }

    /// Slot `s`'s frequency error against signal `j` now (the signal's
    /// offset with the LNB's shift, less the DDC's offset), Hz.
    pub fn freq_error_hz(&self, s: usize, j: usize) -> f64 {
        self.state.lock().unwrap().freq_err_hz(s, j)
    }

    /// The offset slot `s`'s DDC removes (from DDC_FINC), Hz.
    pub fn ddc_offset_hz(&self, s: usize) -> f64 {
        let st = self.state.lock().unwrap();
        let fs = st.air.first().map(|a| a.sig.adc_rate).unwrap_or(12e6);
        st.slot_offset(s, fs)
    }

    pub fn set_version(&self, v: u32) {
        self.state.lock().unwrap().version = v;
    }

    pub fn version(&self) -> u32 {
        self.state.lock().unwrap().version
    }

    /// The LLR queue region the device tree gives (None: a 1.x device tree
    /// without map3).
    pub fn set_llrq_region(&self, r: Option<LlrqRegion>) {
        *self.llrq.lock().unwrap() = r;
    }

    /// The PLS decoder reports this code (MODCOD | pilots << 8 | short <<
    /// 9) instead of the signal's; None: the signal's.
    pub fn set_pls_code(&self, code: Option<u32>) {
        self.state.lock().unwrap().pls_code = code;
    }

    /// The PLS decoder decodes no header at all (frames still decode with
    /// the right MODCOD and pilots: a decoder below its confidence).
    pub fn set_pls_quiet(&self, on: bool) {
        self.state.lock().unwrap().pls_quiet = on;
    }

    /// The next `n` acquisitions of the right MODCOD and pilots lock falsely
    /// (frame sync locked, every frame failing, no PLS decode) until the
    /// slot is restarted.
    pub fn set_false_locks(&self, n: u32) {
        self.state.lock().unwrap().false_locks = n;
    }

    /// Whether a slot of the simulated core is enabled.
    pub fn enabled(&self) -> bool {
        self.state.lock().unwrap().slots.iter().any(|x| x.enabled)
    }

    /// Whether slot `s` is enabled.
    pub fn slot_enabled(&self, s: usize) -> bool {
        self.state.lock().unwrap().slots[s].enabled
    }

    /// The register mock (tests inspect the writes).
    pub fn regs(&self) -> &Arc<MockRegs> {
        &self.regs
    }
}
