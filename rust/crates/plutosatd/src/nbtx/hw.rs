//! Register-level driver of the PL IQ transmitter (`iqtx` 1.x,
//! `regs/iqtx.toml`, `iqtx/README.md` "Software interface"), generic over
//! [`RegIo`] (the UIO maps, or a mock in the tests).
//!
//! The register map is looked up by name in plutosat-regs' list of cores
//! at run time, so this daemon builds against a register set without
//! `iqtx.toml` too (then narrowband transmit is not available on the
//! board).
//!
//! Sequence (README): stop and wait for idle; TX_SRC = IQ and wait until it
//! is the active source (the DVB-S2 transmitter must be silent: the DAC
//! owner rule of [`crate::dac`] keeps it off); RATE 50 (48 kS/s), RAMP 8,
//! GAIN, FINC, the ring (the whole 1 MB map), CTRL = 1: the core starts at
//! the first block written. Samples are `{Q, I}` words, WPTR advances in
//! whole 64-byte blocks (16 pairs). Stop: CTRL = 0 (ramp down, flush),
//! wait for idle, TX_SRC = DVB-S2 (the reset default, so DATV software
//! that does not know this core keeps working).

use super::driver::{IqTxFactory, IqTxHw, IqTxSetup, IqTxStatus};
use plutosat_hw::{CoreDev, RegIo, UioMap};
use plutosat_regs::{Core, Field, Reg};
use std::time::{Duration, Instant};

/// CIC interpolation: 12 MS/s / (5 x 50) = 48 kS/s.
pub const RATE_R: u32 = 50;
pub const RATE: f64 = 12e6 / (5.0 * RATE_R as f64);
/// Ramp 2^8 input samples (5.3 ms at 48 kS/s).
pub const RLOG: u32 = 8;
const SRC_DVBS2: u32 = 0;
const SRC_IQ: u32 = 1;

/// The iqtx core of this build's register set, if it has one.
pub fn core() -> Option<&'static Core> {
    plutosat_regs::ALL.iter().copied().find(|c| c.name == "iqtx")
}

/// The registers the driver uses, resolved by name.
#[derive(Clone, Copy)]
struct Map {
    version: usize,
    id: (usize, u32),
    ctrl: Reg,
    tx_src: Reg,
    status: Reg,
    active: Field,
    busy: Field,
    rate: Reg,
    gain: Reg,
    finc: Reg,
    ramp: Reg,
    ring_base: Reg,
    ring_mask: Reg,
    wptr: Reg,
    rptr: Reg,
    lowater: Reg,
    irq_en: Reg,
    samples: Reg,
    underruns: Reg,
}

impl Map {
    fn of(c: &'static Core) -> Result<Map, String> {
        let r = |n: &str| c.reg(n).ok_or_else(|| format!("iqtx register map: no {n}"));
        let status = r("STATUS")?;
        let f = |n: &str| status.field(n).ok_or_else(|| format!("iqtx register map: no STATUS.{n}"));
        Ok(Map {
            version: c.version_offset,
            id: (c.id_offset, c.id_value),
            ctrl: r("CTRL")?,
            tx_src: r("TX_SRC")?,
            active: f("ACTIVE")?,
            busy: f("BUSY")?,
            status,
            rate: r("RATE")?,
            gain: r("GAIN")?,
            finc: r("FINC")?,
            ramp: r("RAMP")?,
            ring_base: r("RING_BASE")?,
            ring_mask: r("RING_MASK")?,
            wptr: r("WPTR")?,
            rptr: r("RPTR")?,
            lowater: r("LOWATER")?,
            irq_en: r("IRQ_EN")?,
            samples: r("SAMPLES")?,
            underruns: r("UNDERRUNS")?,
        })
    }
}

/// The driver: core registers `R`, ring buffer `B` (at physical `ring_phys`).
pub struct PlIqTx<R: RegIo, B: RegIo> {
    regs: R,
    ring: B,
    ring_phys: u64,
    ring_bytes: u32,
    m: Map,
    _uio: Option<plutosat_hw::Uio>,
    fs: f64,
    wptr: u32,
    written: u64,
    running: bool,
}

pub type BoardIqTx = PlIqTx<UioMap, UioMap>;

impl BoardIqTx {
    /// Open and lock the `iqtx` UIO device.
    pub fn open() -> Result<BoardIqTx, String> {
        let c = core().ok_or("this plutosatd was built without the iqtx register map")?;
        let dev = CoreDev::open(c).map_err(|e| match e {
            plutosat_hw::Error::Busy(_) => "iqtx is in use by another process (the iqtx tool?)".to_string(),
            e => e.to_string(),
        })?;
        let ring = dev.map("ring").map_err(|e| e.to_string())?;
        let phys = ring.phys();
        let CoreDev { uio, regs, .. } = dev;
        PlIqTx::new(c, regs, ring, phys, Some(uio))
    }
}

fn wait(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    loop {
        if f() {
            return true;
        }
        if t.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_micros(500));
    }
}

impl<R: RegIo, B: RegIo> PlIqTx<R, B> {
    pub fn new(core: &'static Core, regs: R, ring: B, ring_phys: u64, uio: Option<plutosat_hw::Uio>) -> Result<Self, String> {
        let m = Map::of(core)?;
        let id = regs.read32(m.id.0);
        if id != m.id.1 {
            return Err(format!("iqtx core not found (ID {id:08x})"));
        }
        let v = regs.read32(m.version);
        if v >> 16 != 1 {
            return Err(format!("iqtx core version {v:08x}: this daemon drives 1.x"));
        }
        // the largest power of two the map holds (1 MB), aligned as the core needs
        let mut size = 4096u32;
        while (size as usize) * 2 <= ring.size() {
            size *= 2;
        }
        if (size as usize) > ring.size() || !ring_phys.is_multiple_of(size as u64) {
            return Err(format!("iqtx ring: {} bytes at {ring_phys:#x} (a power of two >= 4096, aligned)", ring.size()));
        }
        Ok(PlIqTx { regs, ring, ring_phys, ring_bytes: size, m, _uio: uio, fs: 12e6, wptr: 0, written: 0, running: false })
    }

    fn rd(&self, r: Reg) -> u32 {
        self.regs.read32(r.offset)
    }

    fn wr(&self, r: Reg, v: u32) {
        self.regs.write32(r.offset, v)
    }

    fn busy(&self) -> bool {
        self.m.busy.get(self.rd(self.m.status)) != 0
    }

    fn active(&self) -> u32 {
        self.m.active.get(self.rd(self.m.status))
    }

    fn finc(&self, hz: f64) -> u32 {
        ((hz / self.fs * 4294967296.0).round() as i64) as i32 as u32
    }

    /// Stop (ramp down, flush) and give the DAC back to DVB-S2.
    fn halt(&mut self) {
        self.wr(self.m.ctrl, 0);
        wait(Duration::from_millis(200), || !self.busy());
        self.wr(self.m.tx_src, SRC_DVBS2);
        self.running = false;
    }
}

impl<R: RegIo + Send, B: RegIo + Send> IqTxHw for PlIqTx<R, B> {
    fn rate(&self) -> f64 {
        RATE
    }

    fn capacity(&self) -> usize {
        // a block short of the ring (WPTR - RPTR at most the ring size)
        (self.ring_bytes as usize - 64) / 4
    }

    fn start(&mut self, s: &IqTxSetup) -> Result<(), String> {
        self.fs = s.fs;
        self.wr(self.m.ctrl, 0);
        if !wait(Duration::from_millis(200), || !self.busy()) {
            return Err("iqtx: the core does not stop (STATUS.BUSY)".into());
        }
        self.wr(self.m.tx_src, SRC_IQ);
        if !wait(Duration::from_millis(500), || self.active() == SRC_IQ) {
            self.wr(self.m.tx_src, SRC_DVBS2);
            return Err("iqtx: the DAC source does not switch to IQ (is the DVB-S2 transmitter sending?)".into());
        }
        self.wr(self.m.rate, RATE_R);
        self.wr(self.m.ramp, RLOG);
        self.wr(self.m.gain, (s.gain.clamp(0.0, 3.99) * 16384.0).round() as u32);
        self.wr(self.m.finc, self.finc(s.nco_hz));
        self.wr(self.m.ring_base, self.ring_phys as u32);
        self.wr(self.m.ring_mask, self.ring_bytes - 1);
        self.wr(self.m.lowater, 0);
        self.wr(self.m.irq_en, 0);
        // after a stop RPTR = WPTR & ~63: continue from there
        self.wptr = self.rd(self.m.rptr) & !63;
        self.wr(self.m.wptr, self.wptr);
        self.written = 0;
        self.wr(self.m.ctrl, 1);
        self.running = true;
        Ok(())
    }

    fn write(&mut self, iq: &[i16]) -> Result<usize, String> {
        if !self.running {
            return Err("iqtx: not started".into());
        }
        let fill = self.wptr.wrapping_sub(self.rd(self.m.rptr));
        let room = (self.ring_bytes - 64).saturating_sub(fill) / 4;
        let n = ((iq.len() / 2).min(room as usize)) / 16 * 16;
        let mask = self.ring_bytes - 1;
        for p in iq[..2 * n].chunks_exact(2) {
            let w = (p[0] as u16 as u32) | ((p[1] as u16 as u32) << 16);
            self.ring.write32((self.wptr & mask) as usize, w);
            self.wptr = self.wptr.wrapping_add(4);
        }
        // the samples are in memory before the core may fetch them
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        self.wr(self.m.wptr, self.wptr);
        self.written += n as u64;
        Ok(n)
    }

    fn queued(&self) -> usize {
        // before the first start WPTR is ours (0) and RPTR the core's from
        // an earlier run (e.g. the iqtx tool's): no difference to report
        if !self.running {
            return 0;
        }
        (self.wptr.wrapping_sub(self.rd(self.m.rptr)) / 4) as usize
    }

    fn set_nco(&mut self, nco_hz: f64) {
        self.wr(self.m.finc, self.finc(nco_hz));
    }

    fn set_gain(&mut self, gain: f64) {
        self.wr(self.m.gain, (gain.clamp(0.0, 3.99) * 16384.0).round() as u32);
    }

    fn status(&self) -> IqTxStatus {
        IqTxStatus {
            version: self.regs.read32(self.m.version),
            running: self.busy(),
            written: self.written,
            read: self.rd(self.m.samples) as u64,
            underruns: self.rd(self.m.underruns) as u64,
        }
    }

    fn stop(&mut self) {
        self.halt();
    }
}

impl<R: RegIo, B: RegIo> Drop for PlIqTx<R, B> {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The board's iqtx core, if this build and the bitstream have one.
pub fn board_factory() -> Option<IqTxFactory> {
    let root = plutosat_hw::SysRoot::default();
    if plutosat_hw::Uio::find(&root, "iqtx").is_none() {
        tracing::info!("no iqtx UIO device: narrowband transmit not available");
        return None;
    }
    if core().is_none() {
        tracing::warn!("iqtx UIO device found, but this plutosatd was built without regs/iqtx.toml: narrowband transmit not available");
        return None;
    }
    Some(std::sync::Arc::new(|| BoardIqTx::open().map(|d| Box::new(d) as Box<dyn IqTxHw>)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use plutosat_hw::{MockOp, MockRegs};
    use std::sync::Arc;

    /// A model of the core's control: STATUS follows CTRL / TX_SRC, the
    /// core fetches everything written at once (RPTR = WPTR & ~63).
    fn mock(c: &'static Core) -> Arc<MockRegs> {
        let m = Map::of(c).unwrap();
        let regs = Arc::new(MockRegs::with_hook(c.size, move |w, op| {
            if let MockOp::Write(off, v) = op {
                if off == m.wptr.offset {
                    w[m.samples.offset / 4] = w[m.samples.offset / 4].wrapping_add((v & !63).wrapping_sub(w[m.rptr.offset / 4]) / 4);
                    w[m.rptr.offset / 4] = v & !63;
                }
                if off == m.ctrl.offset || off == m.tx_src.offset {
                    let ctrl = if off == m.ctrl.offset { v } else { w[m.ctrl.offset / 4] };
                    let src = if off == m.tx_src.offset { v } else { w[m.tx_src.offset / 4] };
                    w[m.status.offset / 4] = m.active.val(src) | m.busy.val(ctrl & 1);
                }
            }
        }));
        regs.poke(c.id_offset, c.id_value);
        regs.poke(c.version_offset, 0x0001_0000);
        regs
    }

    #[test]
    fn start_write_stop_sequence() {
        let Some(c) = core() else {
            eprintln!("this build has no iqtx register map: skipped");
            return;
        };
        let m = Map::of(c).unwrap();
        let regs = mock(c);
        let ring = Arc::new(MockRegs::new(1 << 20));
        // RPTR left by an earlier run (e.g. the iqtx tool): nothing queued before the start
        regs.poke(m.rptr.offset, 0x0123_4540);
        let mut d = PlIqTx::new(c, regs.clone(), ring.clone(), 0x3E70_0000, None).unwrap();
        assert_eq!(d.queued(), 0);
        regs.poke(m.rptr.offset, 0);
        assert_eq!(d.rate(), 48000.0);
        assert_eq!(d.capacity(), ((1 << 20) - 64) / 4);
        regs.clear_log();
        d.start(&IqTxSetup { fs: 12e6, nco_hz: -1e6, gain: 1.0 }).unwrap();
        let w = regs.writes();
        let pos = |off: usize, v: u32| w.iter().position(|&x| x == (off, v)).unwrap_or_else(|| panic!("no write {off:#x} = {v:#x}: {w:x?}"));
        // the source first, CTRL = 1 last
        assert!(pos(m.tx_src.offset, 1) < pos(m.ctrl.offset, 1));
        assert!(pos(m.rate.offset, 50) < pos(m.ctrl.offset, 1));
        pos(m.gain.offset, 0x4000);
        pos(m.finc.offset, (-357913941i32) as u32);
        pos(m.ring_base.offset, 0x3E70_0000);
        pos(m.ring_mask.offset, 0xFFFFF);
        // samples: {Q, I} words, whole blocks only
        let iq: Vec<i16> = (0..40).flat_map(|k| [k as i16, -(k as i16)]).collect();
        assert_eq!(d.write(&iq).unwrap(), 32);
        assert_eq!(ring.peek(4), 1u32 | ((-1i16 as u16 as u32) << 16));
        assert_eq!(regs.peek(m.wptr.offset), 128);
        assert_eq!(d.queued(), 0, "the mock fetches at once");
        assert_eq!(d.status().read, 32);
        d.set_nco(1e6);
        assert_eq!(regs.peek(m.finc.offset), 357913941);
        d.stop();
        assert_eq!(regs.peek(m.ctrl.offset), 0);
        assert_eq!(regs.peek(m.tx_src.offset), 0, "the DAC goes back to DVB-S2");
        // a second start continues at RPTR
        d.start(&IqTxSetup { fs: 12e6, nco_hz: 0.0, gain: 0.5 }).unwrap();
        assert_eq!(regs.peek(m.wptr.offset), 128);
        assert_eq!(regs.peek(m.gain.offset), 0x2000);
        drop(d);
        assert_eq!(regs.peek(m.tx_src.offset), 0);
    }

    #[test]
    fn wrong_core_is_refused() {
        let Some(c) = core() else { return };
        let regs = mock(c);
        let ring = || Arc::new(MockRegs::new(1 << 20));
        regs.poke(c.id_offset, 0);
        assert!(PlIqTx::new(c, regs.clone(), ring(), 0x3E70_0000, None).is_err());
        regs.poke(c.id_offset, c.id_value);
        regs.poke(c.version_offset, 0x0002_0000);
        assert!(PlIqTx::new(c, regs.clone(), ring(), 0x3E70_0000, None).is_err());
        regs.poke(c.version_offset, 0x0001_0000);
        assert!(PlIqTx::new(c, regs, ring(), 0x3E70_1000, None).is_err(), "unaligned ring");
    }
}
