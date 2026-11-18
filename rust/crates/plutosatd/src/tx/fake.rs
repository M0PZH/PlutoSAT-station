//! A simulated DVB-S2 TX core for host tests and `plutosatd --sim`: the core
//! registers and the axi_dmac are [`MockRegs`] with device-model hooks, the
//! DMA buffer is plain memory; the real driver ([`super::driver::PlTx`])
//! runs on it unchanged.
//!
//! The model consumes the DMA at the symbol rate: a data PLFRAME lasts
//! the code's PLFRAME symbols (QPSK 32490 / 33282 with pilots, 8PSK 21690 /
//! 22194, short frames 8190 / 8370 and 5490 / 5598), a dummy PLFRAME (sent
//! when no BBFRAME is ready) 3330. It is a TX core 1.2 (8PSK and short
//! FECFRAMEs, frame header bits 6 / 5) unless [`FakeTxDevice::set_version`]
//! makes it an older one, which rejects their headers. The DMA moves transfers into a two-frame FIFO as the
//! core does; DATA_FRAMES / DUMMY_FRAMES count at each frame start. Every
//! data frame is checked (header word, length) and its BBFRAME decoded back
//! to TS ([`BbDeframer`]) into a [`TsCheck`]: per-PID continuity, PCR
//! monotonicity and PCR against the air time, the service of the SDT, the
//! access units. With a link to the simulated receiver
//! ([`FakeRxDevice`]) the TS goes "on air" to it: while the core frames, the
//! receiver gets this signal (rate, MODCOD, Gold code, offset of the
//! transmitter) instead of its own simulated one (the AD9363's digital
//! loopback).

use super::driver::{PlTx, NSLOTS, SLOT_BYTES};
use crate::rx::fake::{FakeRxDevice, FakeSignal, Quiet, SimMem, TsSource};
use plutosat_dsp::bbframe::BbDeframer;
use plutosat_dsp::dvbs2::gold_x;
use plutosat_dsp::dvbs2::tx::{HDR_PSK8, HDR_SHORT, VERSION_8PSK};
use plutosat_dsp::modcod::{Modcod, DUMMY_PLFRAME_SYMBOLS};
use plutosat_dsp::mpegts::{Demux, Packet, PID_NULL};
use plutosat_dsp::TS_LEN;
use plutosat_hw::dma::reg as dr;
use plutosat_hw::{DmaBuf, MockOp, MockRegs};
use plutosat_regs::dvbs2_tx as reg;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Physical address the fake DMA buffer pretends to be at.
pub const BUF_PHYS: u64 = 0x3EE0_0000;
/// Core FIFO depth (FECFRAMEs).
pub const FIFO_FRAMES: usize = 2;
/// Packets the "air" holds for the receiver at most.
const AIR_MAX: usize = 4000;

/// The model's time: the real clock, or a virtual one a test advances.
#[derive(Clone)]
pub enum Clock {
    Real(Instant),
    Virtual(Arc<AtomicI64>),
}

impl Clock {
    pub fn real() -> Clock {
        Clock::Real(Instant::now())
    }
    pub fn now_us(&self) -> i64 {
        match self {
            Clock::Real(t) => t.elapsed().as_micros() as i64,
            Clock::Virtual(v) => v.load(Ordering::SeqCst),
        }
    }
}

/// What the decoded TS looked like.
#[derive(Debug, Default)]
pub struct TsCheck {
    pub packets: u64,
    pub nulls: u64,
    /// Packets per PID (nulls included) and the adaptation-field-only PCR
    /// packets among them.
    pub pids: HashMap<u16, u64>,
    pub pcr_only: u64,
    /// Largest gap between two packets of a PID (air time, s).
    pub pid_max_gap_s: HashMap<u16, f64>,
    pid_last_s: HashMap<u16, f64>,
    pub cc_errors: u64,
    cc: HashMap<u16, u8>,
    pub pcrs: u64,
    pub pcr_backwards: u64,
    last_pcr: Option<u64>,
    /// Largest PCR interval, s.
    pub pcr_max_interval_s: f64,
    /// PCR (s) - air time of its packet (s): min and max (their difference
    /// is the PCR jitter against the air schedule).
    pub pcr_air_min: f64,
    pub pcr_air_max: f64,
    pub demux: Demux,
    pub video_aus: u64,
    pub video_keys: u64,
    pub audio_aus: u64,
    /// First / last packet air time, s.
    pub first_air_s: Option<f64>,
    pub last_air_s: f64,
}

impl TsCheck {
    /// One packet that went on air at `air_s`.
    pub fn packet(&mut self, p: &[u8; TS_LEN], air_s: f64) {
        self.packets += 1;
        self.first_air_s.get_or_insert(air_s);
        self.last_air_s = air_s;
        let Ok(pk) = Packet::parse(p) else {
            return;
        };
        *self.pids.entry(pk.pid).or_default() += 1;
        if let Some(t) = self.pid_last_s.insert(pk.pid, air_s) {
            let g = self.pid_max_gap_s.entry(pk.pid).or_default();
            *g = g.max(air_s - t);
        }
        if pk.payload.is_empty() && pk.af.is_some_and(|a| a.pcr.is_some()) {
            self.pcr_only += 1;
        }
        if pk.pid == PID_NULL {
            self.nulls += 1;
            return;
        }
        if !pk.payload.is_empty() {
            if let Some(prev) = self.cc.get(&pk.pid) {
                if pk.cc != (prev + 1) & 15 && !pk.af.is_some_and(|a| a.discontinuity) {
                    self.cc_errors += 1;
                }
            }
            self.cc.insert(pk.pid, pk.cc);
        }
        if let Some(pcr) = pk.af.and_then(|a| a.pcr) {
            if self.demux.pmt.as_ref().is_none_or(|m| m.pcr_pid == pk.pid) {
                if let Some(l) = self.last_pcr {
                    if pcr <= l {
                        self.pcr_backwards += 1;
                    } else {
                        self.pcr_max_interval_s = self.pcr_max_interval_s.max((pcr - l) as f64 / 27e6);
                    }
                }
                let off = pcr as f64 / 27e6 - air_s;
                if self.pcrs == 0 {
                    (self.pcr_air_min, self.pcr_air_max) = (off, off);
                } else {
                    self.pcr_air_min = self.pcr_air_min.min(off);
                    self.pcr_air_max = self.pcr_air_max.max(off);
                }
                self.pcrs += 1;
                self.last_pcr = Some(pcr);
            }
        }
        let (mut v, mut k, mut a) = (0, 0, 0);
        let pmt = self.demux.pmt.clone();
        self.demux.push(p, &mut |au| {
            if au.codec.is_video() {
                v += 1;
                k += au.keyframe as u64;
            } else if pmt.as_ref().is_some_and(|m| m.streams.iter().any(|e| e.pid == au.pid)) {
                a += 1;
            }
        });
        self.video_aus += v;
        self.video_keys += k;
        self.audio_aus += a;
    }

    /// PCR jitter against the air schedule, s.
    pub fn pcr_jitter_s(&self) -> f64 {
        self.pcr_air_max - self.pcr_air_min
    }

    pub fn service(&self) -> Option<(String, String)> {
        self.demux.sdt.as_ref().map(|s| (s.provider.clone(), s.name.clone()))
    }
}

/// Counters of the model.
#[derive(Debug, Default, Clone, Copy)]
struct Counters {
    data: u32,
    dummy: u32,
    len_err: u32,
    hdr_err: u32,
}

struct State {
    clock: Clock,
    fs: f64,
    enabled: bool,
    carrier: bool,
    ctrl: u32,
    sps: u32,
    cic: u32,
    gold_xa: u32,
    finc: u32,
    /// Start of the next frame, µs (model time).
    t_next: f64,
    c: Counters,
    dmac_on: bool,
    pending: VecDeque<(u64, usize)>,
    fifo: VecDeque<Vec<u8>>,
    buf: DmaBuf<Arc<SimMem>>,
    deframer: BbDeframer,
    check: TsCheck,
    link: Option<FakeRxDevice>,
    looped: Option<(Modcod, bool)>,
    /// The VERSION register (8PSK and short frames from 1.2).
    version: u32,
    air: Arc<Mutex<VecDeque<[u8; TS_LEN]>>>,
    /// Data frames' (start time µs, modcod, pilots, DFL bits).
    pub frames: Vec<(f64, Modcod, bool, usize)>,
    keep_frames: bool,
}

impl State {
    fn sym_rate(&self) -> f64 {
        self.fs / ((self.sps & 0x7F).max(1) * (self.cic & 0x3F).max(1)) as f64
    }

    fn gold_n(&self) -> u32 {
        let mut x = 1u32;
        for n in 0..262_143u32 {
            if x == self.gold_xa {
                return n;
            }
            let fb = (x ^ (x >> 7)) & 1;
            x = (x >> 1) | (fb << 17);
        }
        debug_assert_eq!(gold_x(0), 1);
        0
    }

    fn offset_hz(&self) -> f64 {
        if self.ctrl & reg::ctrl::NCO_BYPASS.mask() != 0 {
            0.0
        } else {
            self.finc as i32 as f64 / 4294967296.0 * self.fs
        }
    }

    fn advance(&mut self) {
        if !self.enabled {
            return;
        }
        let now = self.clock.now_us() as f64;
        let mut guard = 0;
        while self.t_next <= now {
            guard += 1;
            if guard > 20_000 {
                self.t_next = now;
                break;
            }
            while self.fifo.len() < FIFO_FRAMES && !self.carrier {
                let Some((src, len)) = self.pending.pop_front() else { break };
                let off = (src - BUF_PHYS) as usize;
                let mut d = vec![0u8; len];
                if off + len <= self.buf.len() {
                    self.buf.copy_out(off, &mut d);
                }
                self.fifo.push_back(d);
            }
            let sr = self.sym_rate();
            let dur = match self.fifo.pop_front() {
                Some(f) => {
                    let t = self.t_next;
                    self.data_frame(&f, t).map(|(m, p)| m.plframe_symbols(p) as f64 / sr * 1e6)
                }
                None => None,
            };
            let dur = dur.unwrap_or_else(|| {
                self.c.dummy += 1;
                DUMMY_PLFRAME_SYMBOLS as f64 / sr * 1e6
            });
            self.t_next += dur;
        }
    }

    /// The code of a frame header word (dvbs2_bb_adapter.sv: {psk8, short,
    /// pilots, rate index}; a core before 1.2 knows QPSK normal frames only).
    fn header_code(&self, h: u32) -> Option<Modcod> {
        let ext = h & (HDR_PSK8 | HDR_SHORT);
        if h >> 24 != 0xB5 || (ext != 0 && self.version < VERSION_8PSK) {
            return None;
        }
        Modcod::from_rate_index((h & 0xF) as usize, h & HDR_PSK8 != 0, h & HDR_SHORT != 0)
    }

    /// A data frame starts at `t` (µs): returns its code and pilots (None:
    /// rejected, a dummy frame goes instead).
    fn data_frame(&mut self, f: &[u8], t: f64) -> Option<(Modcod, bool)> {
        let h = u32::from_le_bytes(f.get(..4)?.try_into().ok()?);
        let Some(m) = self.header_code(h) else {
            self.c.hdr_err += 1;
            return None;
        };
        let pilots = h & 0x10 != 0;
        let kb = m.kbch_bytes();
        if f.len() != (4 + kb + 7) & !7 {
            self.c.len_err += 1;
            return None;
        }
        self.c.data += 1;
        let frame_s = m.plframe_symbols(pilots) as f64 / self.sym_rate();
        if let Some(l) = &self.link {
            if self.looped != Some((m, pilots)) {
                self.looped = Some((m, pilots));
                l.loop_on(FakeSignal {
                    modcod: m,
                    pilots,
                    sym_rate: self.sym_rate(),
                    gold: self.gold_n(),
                    offset_hz: self.offset_hz(),
                    esn0_db: 20.0,
                    adc_rate: self.fs,
                    ts: TsSource::Air(self.air.clone()),
                });
            }
        }
        let mut pkts: Vec<[u8; TS_LEN]> = Vec::new();
        let dfl = ((f[4 + 4] as usize) << 8) | f[4 + 5] as usize;
        if self.keep_frames {
            self.frames.push((t, m, pilots, dfl));
        }
        let _ = self.deframer.frame(&f[4..4 + kb], |p| pkts.push(*p));
        let n = pkts.len().max(1) as f64;
        for (i, p) in pkts.iter().enumerate() {
            let air_s = (t / 1e6) + frame_s * (i as f64 + 0.5) / n;
            self.check.packet(p, air_s);
        }
        if self.link.is_some() {
            let mut a = self.air.lock().unwrap();
            a.extend(pkts.iter());
            while a.len() > AIR_MAX {
                a.pop_front();
            }
        }
        Some((m, pilots))
    }

    fn reg_read(&mut self, off: usize) -> Option<u32> {
        self.advance();
        let r = |x: plutosat_regs::Reg| x.offset;
        Some(match off {
            o if o == r(reg::CTRL) => self.ctrl,
            o if o == r(reg::DATA_FRAMES) => self.c.data,
            o if o == r(reg::DUMMY_FRAMES) => self.c.dummy,
            o if o == r(reg::LEN_ERRORS) => self.c.len_err,
            o if o == r(reg::HDR_ERRORS) => self.c.hdr_err,
            o if o == r(reg::FIFO_FRAMES) => self.fifo.len() as u32,
            // 1.2: bits stored / 2 (QPSK symbols), up to 1.1 symbols
            o if o == r(reg::FIFO_LEVEL) => self
                .fifo
                .iter()
                .map(|f| {
                    let m = f.get(..4).and_then(|b| self.header_code(u32::from_le_bytes(b.try_into().unwrap())));
                    m.map(|m| if self.version >= VERSION_8PSK { m.nldpc() / 2 } else { m.nldpc() / m.bits_per_symbol() }).unwrap_or(32400)
                })
                .sum(),
            o if o == r(reg::DAC_UNDERRUN) => 0,
            _ => return None,
        })
    }

    fn reg_write(&mut self, off: usize, v: u32) {
        let r = |x: plutosat_regs::Reg| x.offset;
        match off {
            o if o == r(reg::CTRL) => {
                self.advance();
                if v & reg::ctrl::RESET.mask() != 0 {
                    self.c = Counters::default();
                    self.fifo.clear();
                    self.deframer = BbDeframer::new();
                }
                let en = v & reg::ctrl::ENABLE.mask() != 0;
                if en && !self.enabled {
                    self.t_next = self.clock.now_us() as f64;
                }
                self.enabled = en;
                self.carrier = v & reg::ctrl::CARRIER_ONLY.mask() != 0;
                self.ctrl = v & !reg::ctrl::RESET.mask();
                if !en || self.carrier {
                    self.looped = None;
                    if let Some(l) = &self.link {
                        l.loop_off();
                    }
                    self.air.lock().unwrap().clear();
                }
            }
            o if o == r(reg::SPS) => self.sps = v,
            o if o == r(reg::CIC) => self.cic = v,
            o if o == r(reg::GOLD_XA) => self.gold_xa = v,
            o if o == r(reg::NCO_FINC) => self.finc = v,
            _ => {}
        }
    }
}

pub type FakeTx = PlTx<Quiet, Quiet, Arc<SimMem>>;

/// The simulated device: open it like the board's `dvbs2-tx`.
#[derive(Clone)]
pub struct FakeTxDevice {
    state: Arc<Mutex<State>>,
    regs: Arc<MockRegs>,
    dmac: Arc<MockRegs>,
    buf: Arc<SimMem>,
    /// Pretend another process holds the core.
    pub busy: Arc<AtomicBool>,
}

impl FakeTxDevice {
    /// A core at DAC rate `fs` on the real clock; `link`: the simulated
    /// receiver that gets the signal.
    pub fn new(fs: f64, link: Option<FakeRxDevice>) -> FakeTxDevice {
        Self::with_clock(fs, link, Clock::real())
    }

    pub fn with_clock(fs: f64, link: Option<FakeRxDevice>, clock: Clock) -> FakeTxDevice {
        let buf = Arc::new(SimMem::new(NSLOTS * SLOT_BYTES));
        let state = Arc::new(Mutex::new(State {
            clock,
            fs,
            enabled: false,
            carrier: false,
            ctrl: 0,
            sps: 0,
            cic: 0,
            gold_xa: 1,
            finc: 0,
            t_next: 0.0,
            c: Counters::default(),
            dmac_on: false,
            pending: VecDeque::new(),
            fifo: VecDeque::new(),
            buf: DmaBuf::new(buf.clone(), BUF_PHYS),
            deframer: BbDeframer::new(),
            check: TsCheck::default(),
            link,
            looped: None,
            version: VERSION_8PSK,
            air: Arc::new(Mutex::new(VecDeque::new())),
            frames: Vec::new(),
            keep_frames: false,
        }));
        let st = state.clone();
        let regs = Arc::new(MockRegs::with_hook(reg::CORE.size, move |w, op| {
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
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
        regs.poke(reg::CORE.version_offset, VERSION_8PSK);
        let st = state.clone();
        let dmac = Arc::new(MockRegs::with_hook(0x1000, move |w, op| {
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
            match op {
                MockOp::Write(dr::CONTROL, v) => {
                    s.dmac_on = v & 1 != 0;
                    if !s.dmac_on {
                        s.pending.clear();
                    }
                }
                MockOp::Write(dr::TRANSFER_SUBMIT, v) if v & 1 != 0 => {
                    if s.dmac_on {
                        let (src, len) = (w[dr::SRC_ADDRESS / 4] as u64, w[dr::X_LENGTH / 4] as usize + 1);
                        s.pending.push_back((src, len));
                    }
                    w[dr::TRANSFER_SUBMIT / 4] = 0;
                }
                MockOp::Read(dr::TRANSFER_SUBMIT, _) => {
                    s.advance();
                    w[dr::TRANSFER_SUBMIT / 4] = (s.pending.len() >= 4) as u32;
                }
                _ => {}
            }
        }));
        dmac.poke(dr::IDENTIFICATION, dr::IDENT);
        FakeTxDevice { state, regs, dmac, buf, busy: Arc::new(AtomicBool::new(false)) }
    }

    /// Open the core (as `BoardTx::open`).
    pub fn open(&self) -> Result<FakeTx, String> {
        if self.busy.load(Ordering::SeqCst) {
            return Err("dvbs2-tx is in use by another process (simulated)".into());
        }
        PlTx::new(Quiet::new(self.regs.clone()), Quiet::new(self.dmac.clone()), self.buf.clone(), BUF_PHYS, None)
    }

    /// Pretend another core version (e.g. 0x0001_0001: no 8PSK, no short
    /// frames).
    pub fn set_version(&self, v: u32) {
        self.state.lock().unwrap().version = v;
        self.regs.poke(reg::CORE.version_offset, v);
    }

    pub fn version(&self) -> u32 {
        self.state.lock().unwrap().version
    }

    /// Run the model up to now (tests with a virtual clock).
    pub fn advance(&self) {
        self.state.lock().unwrap().advance();
    }

    pub fn enabled(&self) -> bool {
        self.state.lock().unwrap().enabled
    }

    pub fn carrier_only(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.enabled && s.carrier
    }

    /// (data frames, dummy frames, length errors, header errors).
    pub fn counters(&self) -> (u32, u32, u32, u32) {
        let s = self.state.lock().unwrap();
        (s.c.data, s.c.dummy, s.c.len_err, s.c.hdr_err)
    }

    /// The symbol rate and NCO offset loaded.
    pub fn loaded(&self) -> (f64, f64) {
        let s = self.state.lock().unwrap();
        (s.sym_rate(), s.offset_hz())
    }

    /// Look at the TS check.
    pub fn with_check<T>(&self, f: impl FnOnce(&TsCheck) -> T) -> T {
        f(&self.state.lock().unwrap().check)
    }

    /// Start a fresh TS check.
    pub fn reset_check(&self) {
        let mut s = self.state.lock().unwrap();
        s.check = TsCheck::default();
        s.deframer = BbDeframer::new();
    }

    /// Keep a log of the data frames (start µs, MODCOD, pilots, DFL).
    pub fn keep_frames(&self, on: bool) {
        self.state.lock().unwrap().keep_frames = on;
    }

    pub fn frames(&self) -> Vec<(f64, Modcod, bool, usize)> {
        self.state.lock().unwrap().frames.clone()
    }
}
