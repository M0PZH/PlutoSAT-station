//! A simulated nbiq core for host tests and `plutosatd --sim`: the
//! registers are a [`MockRegs`] with a device-model hook, the ring buffer is
//! plain memory, and the samples come from a synthetic [`Band`]. The real
//! driver ([`super::hw::PlNbiq`]) runs on it unchanged.
//!
//! Each enabled channel produces its samples in real time: every period
//! ([`FakeNbiq::tick`], the driver's interrupt wait) the model generates
//! what the channel would have written since the last one (channel centre
//! = LO + FINC / 2^32 x fs, rate fs / 2R) into its ring and advances WPTR.
//! The overview channel's ring is not filled (the daemon never reads it;
//! its spectrum comes from [`FakeNbiq::capture`], the simulated FFT tap).
//!
//! What the simulated narrowband transmitter plays ([`crate::nbtx::fake`])
//! is added to every channel through [`FakeNbiq::tx_loop`].

use super::band::{Band, Generator};
use super::hw::{PlNbiq, Waiter, PERIOD};
use crate::rx::fake::Quiet;
use plutosat_hw::{MockOp, MockRegs, RegIo};
use plutosat_regs::nbiq as reg;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Physical address the fake ring buffer pretends to be at (the board's:
/// 1 MB aligned, not 2 MB, so a 2.0 core's address rule matters).
pub const RING_PHYS: u64 = 0x3EB0_0000;
pub const RING_BYTES: usize = 4 << 20;

/// Plain memory with bulk access.
pub struct RingMem {
    words: Mutex<Vec<u32>>,
}

impl RingMem {
    fn new(size: usize) -> RingMem {
        RingMem { words: Mutex::new(vec![0; size / 4]) }
    }
}

impl RegIo for RingMem {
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

#[derive(Default)]
struct Chan {
    en: bool,
    finc: u32,
    r: u32,
    base: u32,
    mask: u32,
    wptr: u32,
    gen: Option<Generator>,
}

struct State {
    band: Band,
    lo: f64,
    fs: f64,
    ch: Vec<Chan>,
    t0: Instant,
    last: Instant,
    /// Fill the overview ring too (tests that read it).
    fill_overview: bool,
    /// The simulated LNB's drift.
    lnb: Option<Arc<crate::beacon::sim::SimLnb>>,
    /// A 2.0 core: the ring address is RING_BASE | (WPTR & RING_MASK)
    /// (2.1: RING_BASE + (WPTR & RING_MASK)).
    or_rule: bool,
}

impl State {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn centre(&self, c: usize) -> f64 {
        let f = self.ch[c].finc as i32 as f64 / 4294967296.0 * self.fs;
        self.lo + f
    }

    fn fout(&self, c: usize) -> f64 {
        self.fs / (2.0 * self.ch[c].r.max(2) as f64)
    }

    fn generator(&self, c: usize, t: f64) -> Generator {
        let g = Generator::new(&self.band, self.centre(c), self.fout(c), t);
        match &self.lnb {
            Some(l) => g.with_lnb(l.clone(), l.t_of(self.t0)),
            None => g,
        }
    }

    fn restart_gen(&mut self, c: usize) {
        if self.ch[c].en {
            let g = self.generator(c, self.now());
            self.ch[c].gen = Some(g);
        } else {
            self.ch[c].gen = None;
        }
    }

    fn reg_write(&mut self, off: usize, v: u32) {
        let a = reg::ch::ARRAY;
        if off < a.offset || off >= a.offset + a.stride * a.count {
            return;
        }
        let c = (off - a.offset) / a.stride;
        let r = (off - a.offset) % a.stride;
        if r == reg::ch::CTRL.offset {
            let en = reg::ch::ctrl::EN.get(v) != 0;
            if en && !self.ch[c].en {
                self.ch[c].wptr = 0;
            }
            self.ch[c].en = en;
            self.restart_gen(c);
        } else if r == reg::ch::FINC.offset {
            let old = self.centre(c);
            self.ch[c].finc = v;
            // the band keeps its absolute time: only the centre moves; the
            // core's NCO keeps its phase, and so do the signals of a small move
            let d = self.centre(c) - old;
            let small = d.abs() < 0.02 * self.fout(c);
            match self.ch[c].gen.as_mut() {
                Some(g) if small => g.retune(d),
                _ => self.restart_gen(c),
            }
        } else if r == reg::ch::CIC.offset {
            self.ch[c].r = reg::ch::cic::R.get(v);
        } else if r == reg::ch::RING_BASE.offset {
            self.ch[c].base = v;
        } else if r == reg::ch::RING_MASK.offset {
            self.ch[c].mask = v;
        }
    }

    fn reg_read(&self, off: usize) -> Option<u32> {
        let a = reg::ch::ARRAY;
        if off < a.offset || off >= a.offset + a.stride * a.count {
            return None;
        }
        let c = (off - a.offset) / a.stride;
        ((off - a.offset) % a.stride == reg::ch::WPTR.offset).then_some(self.ch[c].wptr)
    }
}

/// The simulated device: open it like the board's `nbiq`.
#[derive(Clone)]
pub struct FakeNbiq {
    state: Arc<Mutex<State>>,
    regs: Arc<MockRegs>,
    ring: Arc<RingMem>,
    /// Pretend another process holds the core.
    pub busy: Arc<AtomicBool>,
    /// The simulated transmitter's signal on the air (band time).
    tx_loop: Arc<crate::nbtx::fake::TxLoop>,
}

impl FakeNbiq {
    /// A core receiving `band`, the AD9363 at `lo` Hz and `fs` S/s.
    pub fn new(band: Band, lo: f64, fs: f64) -> FakeNbiq {
        let now = Instant::now();
        let state = Arc::new(Mutex::new(State {
            band,
            lo,
            fs,
            ch: (0..reg::ch::COUNT).map(|_| Chan::default()).collect(),
            t0: now,
            last: now,
            fill_overview: false,
            lnb: None,
            or_rule: false,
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
        regs.poke(reg::INFO.offset, 0x0080_7F00 | reg::ch::COUNT as u32);
        FakeNbiq { state, regs, ring: Arc::new(RingMem::new(RING_BYTES)), busy: Arc::new(AtomicBool::new(false)), tx_loop: crate::nbtx::fake::TxLoop::new(now) }
    }

    /// Open the core (as `BoardNbiq::open`).
    pub fn open(&self) -> Result<PlNbiq<Quiet, Arc<RingMem>>, String> {
        if self.busy.load(Ordering::SeqCst) {
            return Err("nbiq is in use by another process (simulated)".into());
        }
        self.state.lock().unwrap().last = Instant::now();
        PlNbiq::new(Quiet::new(self.regs.clone()), self.ring.clone(), RING_PHYS, Waiter::Fake(self.clone()))
    }

    /// Emulate another core version: VERSION, INFO.CHANNELS and, below
    /// 2.1, the 2.0 ring address rule (RING_BASE | offset).
    pub fn set_core(&self, version: u32, channels: usize) {
        self.regs.poke(reg::CORE.version_offset, version);
        self.regs.poke(reg::INFO.offset, 0x0080_7F00 | channels as u32);
        self.state.lock().unwrap().or_rule = version < super::hw::VERSION_2_1;
    }

    /// The AD9363 LO moved (the band stays where it is).
    pub fn set_lo(&self, lo: f64) {
        let mut s = self.state.lock().unwrap();
        s.lo = lo;
        for c in 0..s.ch.len() {
            s.restart_gen(c);
        }
    }

    pub fn set_band(&self, band: Band) {
        let mut s = self.state.lock().unwrap();
        s.band = band;
        for c in 0..s.ch.len() {
            s.restart_gen(c);
        }
    }

    /// Every received signal drifts as the simulated LNB says.
    pub fn set_lnb(&self, lnb: Arc<crate::beacon::sim::SimLnb>) {
        let mut s = self.state.lock().unwrap();
        s.lnb = Some(lnb);
        for c in 0..s.ch.len() {
            s.restart_gen(c);
        }
    }

    pub fn set_fill_overview(&self, on: bool) {
        self.state.lock().unwrap().fill_overview = on;
    }

    /// Whether channel `c` is enabled.
    pub fn enabled(&self, c: usize) -> bool {
        self.state.lock().unwrap().ch[c].en
    }

    /// Centre frequency of channel `c` (LO + NCO).
    pub fn centre(&self, c: usize) -> f64 {
        self.state.lock().unwrap().centre(c)
    }

    /// The transmitted signal the channels receive (the simulated
    /// narrowband transmitter plays onto it).
    pub fn tx_loop(&self) -> Arc<crate::nbtx::fake::TxLoop> {
        self.tx_loop.clone()
    }

    pub fn regs(&self) -> &Arc<MockRegs> {
        &self.regs
    }

    /// The interrupt period: sleep until the next 10 ms tick, then write
    /// what the enabled channels produced meanwhile into their rings.
    pub fn tick(&self) {
        let next = self.state.lock().unwrap().last + PERIOD;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        let mut s = self.state.lock().unwrap();
        let now = Instant::now();
        let dt = (now - s.last).as_secs_f64().min(0.5);
        s.last = now;
        let fill4 = s.fill_overview;
        let or_rule = s.or_rule;
        let (lo, fs) = (s.lo, s.fs);
        let mut buf: Vec<i16> = Vec::new();
        let mut ring = self.ring.words.lock().unwrap();
        for (c, ch) in s.ch.iter_mut().enumerate() {
            if !ch.en || (c == super::hw::OVERVIEW_CH && !fill4) {
                continue;
            }
            let Some(g) = ch.gen.as_mut() else { continue };
            let n = g.samples_for(dt);
            buf.clear();
            let t_first = g.time();
            g.generate(n, &mut buf);
            let fout = fs / (2.0 * ch.r.max(2) as f64);
            let centre = lo + ch.finc as i32 as f64 / 4294967296.0 * fs;
            self.tx_loop.add(centre, fout, t_first, &mut buf);
            // the byte address of the core's write (2.1: base + offset; 2.0:
            // base | offset), as a word index into the buffer
            let (base, mask, len) = (ch.base as u64, ch.mask as u64, ring.len());
            let at = |wp: u32| -> Option<usize> {
                let off = wp as u64 & mask;
                let a = if or_rule { base | off } else { base + off };
                a.checked_sub(RING_PHYS).map(|a| a as usize / 4).filter(|&i| i < len)
            };
            if at(0).is_none() || at(ch.mask & !3).is_none() {
                continue;
            }
            for s in buf.chunks_exact(2) {
                let w = (s[0] as u16 as u32) | (s[1] as u16 as u32) << 16;
                ring[at(ch.wptr).unwrap()] = w;
                ch.wptr = ch.wptr.wrapping_add(4);
            }
        }
    }

    /// The simulated FFT tap: `n` consecutive samples of channel `c` from
    /// now (None if it is disabled), interleaved int16 I, Q.
    pub fn capture(&self, c: usize, n: usize) -> Option<(Vec<i16>, f64, f64)> {
        let (mut g, centre, fout, t) = {
            let s = self.state.lock().unwrap();
            if !s.ch[c].en {
                return None;
            }
            // the last n samples' worth before now: the transmitter's
            // signal is known up to now
            let t = (s.now() - n as f64 / s.fout(c)).max(0.0);
            (s.generator(c, t), s.centre(c), s.fout(c), t)
        };
        let mut v = Vec::with_capacity(2 * n);
        g.generate(n, &mut v);
        self.tx_loop.add(centre, fout, t, &mut v);
        Some((v, centre, fout))
    }
}
