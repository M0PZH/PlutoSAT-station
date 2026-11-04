//! A simulated DVB-S2 RX core for host tests and `plutosatd --sim`: the
//! core registers and the axi_dmac are [`MockRegs`] with device-model
//! hooks, the DMA buffer is plain memory. The real driver
//! ([`super::driver::PlRx`]) runs on it unchanged.
//!
//! The model "receives" a [`FakeSignal`] in real time: when the loaded
//! decimation (symbol rate) and Gold code match, frame sync locks after
//! [`ACQ_FRAMES`] frames (as on the board, whatever MODCOD / pilots it was
//! told); if the MODCOD, pilots and the frequency offset match as well, every frame decodes and its BBFRAME (built from the signal's
//! transport stream with the real [`BbFramer`]) arrives as a DMA packet,
//! otherwise frames fail (LDPC / BCH) like a wrong code rate does. The
//! status registers, BER counters and constellation snapshot follow.
//!
//! The PLS decoder (core >= 1.2, the default; [`FakeRxDevice::set_version`]
//! pretends an older core) decodes the signal's PLHEADER on every frame
//! while frame sync is locked with the right pilot setting (with the wrong
//! one the board's frame sync predicts the wrong frame length and, without
//! dummy frames, finds no data headers); [`FakeRxDevice::set_pls_code`]
//! makes it report another code (e.g. an 8PSK MODCOD).
//!
//! [`FakeRxDevice::set_false_locks`] makes the next acquisitions with the
//! right MODCOD and pilots go wrong like RX core 1.3's on a TS of null
//! packets: frame sync locked, every frame failing, no PLS decode, until
//! the core is restarted.

use super::driver::{PlRx, NSLOTS, PKT_BYTES};
use plutosat_dsp::bbframe::BbFramer;
use plutosat_dsp::dvbs2::gold_init;
use plutosat_dsp::modcod::{plframe_symbols, ts_bitrate, Modcod};
use plutosat_dsp::mpegts::{null_packet, Codec, MuxConfig, Muxer};
use plutosat_dsp::TS_LEN;
use plutosat_hw::dma::reg as dr;
use plutosat_hw::{DmaBuf, MockOp, MockRegs, RegIo};
use plutosat_regs::dvbs2_rx as reg;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Frames from the start (or the signal's appearance) to frame sync lock.
pub const ACQ_FRAMES: u64 = 3;
/// Physical address the fake DMA buffer pretends to be at.
pub const BUF_PHYS: u64 = 0x3EF0_0000;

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

pub type FakeRx = PlRx<Quiet, Quiet, Arc<SimMem>>;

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

    /// A frame went by that the receiver did not decode (not in sync, still
    /// acquiring, LDPC failed): what the transmitter had on air is gone, it
    /// does not wait for the receiver (else the loop of `--sim` would delay
    /// the downlink by everything sent before the receiver locked).
    fn missed(&mut self) {
        if let TsSource::Air(q) = self {
            q.lock().unwrap().clear();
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

struct State {
    sig: FakeSignal,
    /// The receiver's own signal while the transmitter's is looped in.
    base: Option<FakeSignal>,
    present: bool,
    // core configuration as written
    enabled: bool,
    modcod_reg: u32,
    gold_xa: u32,
    ddc_cfg: u32,
    ddc_cic: u32,
    ddc_finc: u32,
    /// Acquisition start (enable or the signal's appearance) and frames since.
    t0: Instant,
    k: u64,
    locked: bool,
    c: Counters,
    count: u16,
    framer: Option<BbFramer>,
    ber_acc: f64,
    // DMA
    dmac_on: bool,
    next_id: u32,
    pending: VecDeque<(u32, u64)>,
    done_mask: u32,
    buf: DmaBuf<Arc<SimMem>>,
    // constellation
    snap_at: Option<Instant>,
    snap_addr: u32,
    rng: u64,
    pkt: Vec<u8>,
    // PLS decoder
    version: u32,
    pls_code: Option<u32>,
    pls_last: u32,
    pls_data: u32,
    pls_n: u16,
    pls_data_n: u16,
    pls_seen: u32,
    /// Acquisitions of the right code still to go wrong, and whether the
    /// current one did.
    false_locks: u32,
    bad: bool,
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

    fn cfg_modcod(&self) -> Option<Modcod> {
        Modcod::from_modcod(self.modcod_reg & 0x1F)
    }
    fn cfg_pilots(&self) -> bool {
        (self.modcod_reg >> 8) & 1 != 0
    }

    /// Frame sync can lock: rate and Gold code match (like the PL core, whose
    /// coherent frame-type decision follows the received frames, it locks
    /// whatever MODCOD and pilot setting it was told).
    fn sync_ok(&self) -> bool {
        // total decimation R x D: DDC_CFG[5:0] = D, DDC_CIC[5:0] = R (0 / 1: no CIC)
        let want = (self.sig.adc_rate / (2.0 * self.sig.sym_rate)).round() as u32;
        let r = (self.ddc_cic & 0x3F).max(1);
        self.present && self.enabled && r * (self.ddc_cfg & 0x3F) == want && self.gold_xa == gold_init(self.sig.gold).0
    }

    fn freq_err_hz(&self) -> f64 {
        let off = -(self.ddc_finc as i32 as f64) / 4294967296.0 * self.sig.adc_rate;
        self.sig.offset_hz - off
    }

    /// Frames decode: everything matches.
    fn decode_ok(&self) -> bool {
        self.sync_ok()
            && self.cfg_modcod() == Some(self.sig.modcod)
            && self.cfg_pilots() == self.sig.pilots
            && self.freq_err_hz().abs() < 0.05 * self.sig.sym_rate
    }

    fn frame_s(&self) -> f64 {
        plframe_symbols(self.sig.pilots) as f64 / self.sig.sym_rate
    }

    /// Produce the frames due by now.
    fn advance(&mut self) {
        if !self.enabled {
            return;
        }
        let due = (self.t0.elapsed().as_secs_f64() / self.frame_s()) as u64;
        // at most 64 frames per call (after a long pause the rest is skipped)
        if due > self.k + 64 {
            self.k = due - 64;
        }
        while self.k < due {
            self.k += 1;
            if !self.sync_ok() {
                if self.locked {
                    self.locked = false;
                    self.c.fs_lost += 1;
                }
                self.sig.ts.missed();
                continue;
            }
            if self.k <= ACQ_FRAMES {
                self.sig.ts.missed();
                continue;
            }
            if !self.locked {
                self.locked = true;
                self.c.fs_found += 1;
                let right = self.cfg_modcod() == Some(self.sig.modcod) && self.cfg_pilots() == self.sig.pilots;
                self.bad = right && self.false_locks > 0;
                self.false_locks -= self.bad as u32;
            }
            self.frame();
            self.pls_decode();
        }
    }

    /// The PLS decoder sees this frame's header (frame sync locked).
    fn pls_decode(&mut self) {
        if self.version < plutosat_dsp::dvbs2::rx::VERSION_PLS || self.cfg_pilots() != self.sig.pilots || self.bad {
            return;
        }
        use plutosat_dsp::dvbs2::rx::{PLS_CARRIER, PLS_CONF, PLS_VALID};
        let code = self.pls_code.unwrap_or(self.sig.modcod.modcod() | (self.sig.pilots as u32) << 8);
        let car = if self.decode_ok() { PLS_CARRIER } else { 0 };
        self.pls_n = self.pls_n.wrapping_add(1);
        self.pls_last = code | PLS_CONF | car | PLS_VALID | (self.pls_n as u32) << 16;
        if code & plutosat_dsp::dvbs2::rx::PLS_SHORT == 0 {
            self.pls_seen |= 1 << (code & 31);
        }
        if code & 31 != 0 {
            self.pls_data_n = self.pls_data_n.wrapping_add(1);
            self.pls_data = code | PLS_CONF | car | PLS_VALID | (self.pls_data_n as u32) << 16;
        }
    }

    fn frame(&mut self) {
        let Some(m) = self.cfg_modcod() else { return };
        self.c.frames += 1;
        let ok = self.decode_ok() && !self.bad;
        let kb = m.kbch_bytes();
        self.pkt.clear();
        self.pkt.resize(8 + kb, 0);
        if ok {
            self.c.ldpc_frames += 1;
            let ber = 0.5 * erfc((10f64.powf(self.sig.esn0_db / 10.0) / 2.0).sqrt());
            self.ber_acc += ber * m.kldpc() as f64;
            let e = self.ber_acc.floor();
            self.ber_acc -= e;
            self.c.raw_err = self.c.raw_err.wrapping_add(e as u32);
            self.c.raw_bits = self.c.raw_bits.wrapping_add(m.kldpc());
            let t = self.k as f64 * self.frame_s();
            let framer = self.framer.get_or_insert_with(|| BbFramer::new(m, 0.35));
            let sig = &mut self.sig;
            let mut out = std::mem::take(&mut self.pkt);
            framer.build(|p| { sig.ts.next(t, p); true }, &mut out[8..]);
            self.pkt = out;
        } else {
            self.c.ldpc_failed += 1;
            self.c.bch_failed += 1;
            self.sig.ts.missed();
        }
        let h: u64 = kb as u64
            | (self.count as u64) << 16
            | (m.modcod() as u64) << 32
            | (self.cfg_pilots() as u64) << 37
            | (if ok { 5 } else { 50 }) << 40
            | (ok as u64) << 48
            | (ok as u64) << 49
            | 0xB5 << 56;
        self.pkt[..8].copy_from_slice(&h.to_le_bytes());
        self.count = self.count.wrapping_add(1);
        if let (true, Some((id, dest))) = (self.dmac_on, self.pending.pop_front()) {
            let off = (dest - BUF_PHYS) as usize;
            let n = self.pkt.len().div_ceil(8) * 8;
            self.pkt.resize(n, 0);
            if off + n <= self.buf.len() {
                self.buf.copy_in(off, &self.pkt);
            }
            self.done_mask |= 1 << id;
        } else {
            self.c.pkt_dropped += 1;
        }
    }

    fn reg_read(&mut self, off: usize) -> Option<u32> {
        self.advance();
        let r = |x: plutosat_regs::Reg| x.offset;
        Some(match off {
            o if o == r(reg::FS_STATE) => {
                if self.locked {
                    2
                } else if self.sync_ok() {
                    1
                } else {
                    0
                }
            }
            o if o == r(reg::FS_FOUND) => self.c.fs_found,
            o if o == r(reg::FS_LOST) => self.c.fs_lost,
            o if o == r(reg::FS_FLYWHEEL) => 0,
            o if o == r(reg::FREQ) => {
                if self.locked {
                    (self.freq_err_hz() / self.sig.sym_rate * 4294967296.0) as i64 as u32
                } else {
                    0
                }
            }
            o if o == r(reg::AMP) || o == r(reg::ENERGY) => {
                let amp = 5793.0f64;
                let snr = if self.locked { self.sig.esn0_db } else { -3.0 };
                if o == r(reg::AMP) {
                    amp as u32
                } else {
                    (amp * amp * (1.0 + 10f64.powf(-snr / 10.0)) / 16.0) as u32
                }
            }
            o if o == r(reg::AGC_GAIN) => 5324,
            o if o == r(reg::FRAMES) => self.c.frames,
            o if o == r(reg::LDPC_FRAMES) => self.c.ldpc_frames,
            o if o == r(reg::LDPC_FAILED) => self.c.ldpc_failed,
            o if o == r(reg::PKT_DROPPED) => self.c.pkt_dropped,
            o if o == r(reg::PKT_SENT) => self.c.frames - self.c.pkt_dropped,
            o if o == r(reg::BCH) => self.c.bch_corrected | self.c.bch_failed << 16,
            o if o == r(reg::RAW_ERR) => self.c.raw_err,
            o if o == r(reg::RAW_BITS) => self.c.raw_bits,
            o if o == r(reg::BCH_BITERR) => self.c.bch_biterr,
            o if o == r(reg::CARRIER_ACQ) => self.c.fs_found,
            o if o == r(reg::PLS_LAST) && self.version >= plutosat_dsp::dvbs2::rx::VERSION_PLS => self.pls_last,
            o if o == r(reg::PLS_DATA) && self.version >= plutosat_dsp::dvbs2::rx::VERSION_PLS => self.pls_data,
            o if o == r(reg::PLS_FREQ) => 0,
            o if o == r(reg::PLS_SEEN) && self.version >= plutosat_dsp::dvbs2::rx::VERSION_PLS => self.pls_seen,
            o if o == r(reg::SNAP_CTRL) => match self.snap_at {
                None => 0,
                Some(t) if t.elapsed().as_secs_f64() < 1024.0 / self.sig.sym_rate => 1,
                Some(_) => 2,
            },
            o if o == r(reg::SNAP_DATA) => {
                self.snap_addr = (self.snap_addr + 1) % 1024;
                let a = 4096.0;
                let (i, q) = if self.locked {
                    let s = a / 10f64.powf(self.sig.esn0_db / 20.0);
                    let (si, sq) = (if self.rand() < 0.5 { a } else { -a }, if self.rand() < 0.5 { a } else { -a });
                    (si + s * self.gauss(), sq + s * self.gauss())
                } else {
                    let ph = self.rand() * std::f64::consts::TAU;
                    let r = a * 1.41 * (0.7 + 0.6 * self.rand());
                    (r * ph.cos(), r * ph.sin())
                };
                let c = |x: f64| x.round().clamp(-32768.0, 32767.0) as i16 as u16 as u32;
                c(i) | c(q) << 16
            }
            _ => return None,
        })
    }

    fn reg_write(&mut self, off: usize, v: u32) {
        let r = |x: plutosat_regs::Reg| x.offset;
        match off {
            o if o == r(reg::CTRL) => {
                if v & 2 != 0 {
                    // soft reset: counters and state restart
                    self.c = Counters::default();
                    (self.pls_last, self.pls_data, self.pls_n, self.pls_data_n, self.pls_seen) = (0, 0, 0, 0, 0);
                    self.enabled = false;
                    self.locked = false;
                    self.bad = false;
                    self.framer = None;
                }
                let en = v & 1 != 0;
                if en && !self.enabled {
                    self.t0 = Instant::now();
                    self.k = 0;
                }
                if !en {
                    self.locked = false;
                }
                self.enabled = en;
            }
            o if o == r(reg::MODCOD) => self.modcod_reg = v,
            o if o == r(reg::GOLD_XA) => self.gold_xa = v,
            o if o == r(reg::DDC_CFG) => self.ddc_cfg = v,
            o if o == r(reg::DDC_CIC) => self.ddc_cic = v,
            o if o == r(reg::DDC_FINC) => self.ddc_finc = v,
            o if o == r(reg::SNAP_CTRL) => {
                if v & 1 != 0 {
                    self.snap_at = Some(Instant::now());
                }
            }
            o if o == r(reg::SNAP_ADDR) => self.snap_addr = v,
            o if o == r(reg::PLS_SEEN) => self.pls_seen &= !v,
            _ => {}
        }
    }
}

/// The simulated device: open it like the board's `dvbs2-rx`.
#[derive(Clone)]
pub struct FakeRxDevice {
    state: Arc<Mutex<State>>,
    regs: Arc<MockRegs>,
    dmac: Arc<MockRegs>,
    buf: Arc<SimMem>,
    /// Pretend another process holds the core.
    pub busy: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeRxDevice {
    pub fn new(sig: FakeSignal) -> FakeRxDevice {
        let buf = Arc::new(SimMem::new(NSLOTS * PKT_BYTES));
        let state = Arc::new(Mutex::new(State {
            sig,
            base: None,
            present: true,
            enabled: false,
            modcod_reg: 0,
            gold_xa: 0,
            ddc_cfg: 0,
            ddc_cic: 0,
            ddc_finc: 0,
            t0: Instant::now(),
            k: 0,
            locked: false,
            c: Counters::default(),
            count: 0,
            framer: None,
            ber_acc: 0.0,
            dmac_on: false,
            next_id: 0,
            pending: VecDeque::new(),
            done_mask: 0,
            buf: DmaBuf::new(buf.clone(), BUF_PHYS),
            snap_at: None,
            snap_addr: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
            pkt: Vec::with_capacity(PKT_BYTES),
            version: reg::CORE.version_value,
            pls_code: None,
            pls_last: 0,
            pls_data: 0,
            pls_n: 0,
            pls_data_n: 0,
            pls_seen: 0,
            false_locks: 0,
            bad: false,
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
        regs.poke(reg::CORE.id_offset, reg::CORE.id_value);
        regs.poke(reg::CORE.version_offset, reg::CORE.version_value);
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
        FakeRxDevice { state, regs, dmac, buf, busy: Arc::new(false.into()) }
    }

    /// Open the core (as `BoardRx::open`).
    pub fn open(&self) -> Result<FakeRx, String> {
        if self.busy.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("dvbs2-rx is in use by another process (simulated)".into());
        }
        PlRx::new(Quiet::new(self.regs.clone()), Quiet::new(self.dmac.clone()), self.buf.clone(), BUF_PHYS, None)
    }

    /// Switch the signal on / off (it is re-acquired when it comes back).
    pub fn set_present(&self, on: bool) {
        let mut s = self.state.lock().unwrap();
        if on && !s.present {
            s.t0 = Instant::now();
            s.k = 0;
        }
        s.present = on;
    }

    /// The simulated transmitter's signal replaces the receiver's own (or
    /// changes); it is acquired anew.
    pub fn loop_on(&self, sig: FakeSignal) {
        let mut s = self.state.lock().unwrap();
        let old = std::mem::replace(&mut s.sig, sig);
        if s.base.is_none() {
            s.base = Some(old);
        }
        s.t0 = Instant::now();
        s.k = 0;
        s.locked = false;
        s.framer = None;
    }

    /// The transmitter stopped: the receiver's own signal again.
    pub fn loop_off(&self) {
        let mut s = self.state.lock().unwrap();
        if let Some(b) = s.base.take() {
            s.sig = b;
            s.t0 = Instant::now();
            s.k = 0;
            s.locked = false;
            s.framer = None;
        }
    }

    /// Whether the transmitter's signal is looped in.
    pub fn looped(&self) -> bool {
        self.state.lock().unwrap().base.is_some()
    }

    /// Change the simulated signal's MODCOD / pilots.
    pub fn set_modcod(&self, m: Modcod, pilots: bool) {
        let mut s = self.state.lock().unwrap();
        s.sig.modcod = m;
        s.sig.pilots = pilots;
    }

    /// Pretend a core of this VERSION (before [`FakeRxDevice::open`]); below
    /// 1.2 it has no PLS decoder (its registers read 0).
    pub fn set_version(&self, v: u32) {
        self.state.lock().unwrap().version = v;
        self.regs.poke(reg::CORE.version_offset, v);
    }

    /// The PLS decoder reports this code (MODCOD | pilots << 8 | short <<
    /// 9) instead of the signal's; None: the signal's.
    pub fn set_pls_code(&self, code: Option<u32>) {
        self.state.lock().unwrap().pls_code = code;
    }

    /// The next `n` acquisitions of the right MODCOD and pilots lock falsely
    /// (frame sync locked, every frame failing, no PLS decode) until the
    /// core is restarted.
    pub fn set_false_locks(&self, n: u32) {
        self.state.lock().unwrap().false_locks = n;
    }

    /// Whether the simulated core is enabled.
    pub fn enabled(&self) -> bool {
        self.state.lock().unwrap().enabled
    }

    /// The register mock (tests inspect the writes).
    pub fn regs(&self) -> &Arc<MockRegs> {
        &self.regs
    }
}
