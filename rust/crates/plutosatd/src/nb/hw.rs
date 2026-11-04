//! Register-level driver of the PL narrowband IQ core (nbiq 2.x,
//! `regs/nbiq.toml`), the sequence of `plutosat nbiq` (plutosat-cli
//! `nbiq.rs`), generic over [`RegIo`] so it runs on the UIO maps and on the
//! simulated core ([`super::fake`]).
//!
//! The daemon's channel plan is fixed: channels 0..3 at 48 kS/s (R = 125)
//! for the users, channel 4 at 600 kS/s (R = 10) for the overview. The
//! filters are designed once for all five channels in use, so enabling,
//! retuning or disabling one channel never changes another one's
//! configuration: a user channel is (re)programmed while only it is
//! disabled, and the NCO (FINC) is retuned phase-continuously while it
//! runs. The FIR engine check (`fir_check`) is made for the full plan.

use plutosat_dsp::nbiq::{design, fir_check, DesignOptions, NbiqDesign, NbiqLimits};
use plutosat_hw::{CoreDev, DmaBuf, RegIo, RegIoExt, Uio, UioMap};
use plutosat_regs::nbiq as reg;
use std::time::Duration;

pub const CLK_HZ: f64 = 100e6;
/// User channels (48 kS/s).
pub const USER_CHANNELS: usize = 4;
/// The overview channel.
pub const OVERVIEW_CH: usize = 4;
pub const USER_RATE: f64 = 48e3;
pub const OVERVIEW_RATE: f64 = 600e3;
/// Interrupt period: 10 ms.
pub const IRQ_PERIOD_CLK: u32 = 1_000_000;
pub const PERIOD: Duration = Duration::from_millis(10);
/// FIR engine load the overview's filter length is chosen for (the
/// hardware limit is 0.9).
pub const PLAN_LOAD: f64 = 0.8;

/// The five channel designs.
#[derive(Debug, Clone)]
pub struct Plan {
    pub user: NbiqDesign,
    pub overview: NbiqDesign,
    pub load: f64,
}

impl Plan {
    /// Design for ADC rate `fs`: 48 k channels with the most taps the core
    /// has, the overview with as many as the engine allows at
    /// [`PLAN_LOAD`] with all five channels running.
    pub fn new(fs: f64) -> Result<Plan, String> {
        let lim = NbiqLimits::default();
        let opt = DesignOptions { budget: Some(lim.budget_for(5)), ..Default::default() };
        let user = design(fs, USER_RATE, &opt, &lim).map_err(|e| e.0)?;
        let mut best = None;
        for np in (1..=lim.npairs_max).rev() {
            let fouts = [user.fout, user.fout, user.fout, user.fout, fs / (2.0 * (fs / (2.0 * OVERVIEW_RATE)).round())];
            let nps = [user.npairs, user.npairs, user.npairs, user.npairs, np];
            let (load, _, ok) = fir_check(&fouts, &nps, &lim);
            if ok && load <= PLAN_LOAD {
                best = Some((np, load));
                break;
            }
        }
        let (np, load) = best.ok_or("nbiq: no FIR plan fits")?;
        let overview = design(fs, OVERVIEW_RATE, &DesignOptions { npairs: Some(np), ..Default::default() }, &lim).map_err(|e| e.0)?;
        Ok(Plan { user, overview, load })
    }

    pub fn design(&self, ch: usize) -> &NbiqDesign {
        if ch == OVERVIEW_CH {
            &self.overview
        } else {
            &self.user
        }
    }
}

/// Ring of a channel: offset in the ring map, size (power of two).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    pub off: usize,
    pub size: u32,
}

/// 2.x layout: Q = the largest power of two <= buffer / 8; channels 0..3
/// get Q at c Q, channel 4 gets 4 Q at 4 Q.
pub fn ring_layout(buf_size: usize, nch: usize) -> Result<Vec<RingLayout>, String> {
    let mut q = 4096usize;
    while q * 16 <= buf_size {
        q *= 2;
    }
    if q * 8 > buf_size {
        return Err(format!("nbiq: ring buffer of {buf_size} bytes too small"));
    }
    Ok((0..nch).map(|c| RingLayout { off: c * q, size: if c < 4 { q as u32 } else { 4 * q as u32 } }).collect())
}

/// How the driver waits for the next period.
pub enum Waiter {
    /// The core's interrupt (UIO).
    Uio(Uio),
    /// The simulated core: sleep, then let it produce the samples.
    Fake(super::fake::FakeNbiq),
}

/// The driver: core registers `R`, ring buffer `B`.
pub struct PlNbiq<R: RegIo, B: RegIo> {
    pub regs: R,
    ring: DmaBuf<B>,
    layout: Vec<RingLayout>,
    waiter: Waiter,
    pub nch: usize,
}

pub type BoardNbiq = PlNbiq<UioMap, UioMap>;

impl BoardNbiq {
    /// Open and lock the `nbiq` UIO device (fails if another process, e.g.
    /// `plutosat nbiq`, holds it).
    pub fn open() -> Result<BoardNbiq, String> {
        let dev = CoreDev::open(&reg::CORE).map_err(|e| match e {
            plutosat_hw::Error::Busy(_) => "nbiq is in use by another process (plutosat nbiq?)".to_string(),
            e => e.to_string(),
        })?;
        let ring = dev.map("ring").map_err(|e| e.to_string())?;
        let phys = ring.phys();
        let CoreDev { uio, regs, .. } = dev;
        PlNbiq::new(regs, ring, phys, Waiter::Uio(uio))
    }
}

impl<R: RegIo, B: RegIo> PlNbiq<R, B> {
    pub fn new(regs: R, ring: B, ring_phys: u64, waiter: Waiter) -> Result<Self, String> {
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("nbiq core not found (ID {id:08x})"));
        }
        let major = regs.read32(reg::CORE.version_offset) >> 16;
        let info = regs.rd(reg::INFO);
        let nch = reg::info::CHANNELS.get(info) as usize;
        if major < 2 || nch < 5 || nch > reg::ch::COUNT {
            return Err(format!("nbiq: version {major}.x with {nch} channels (the daemon needs 2.x with 5)"));
        }
        let layout = ring_layout(ring.size(), nch)?;
        let d = PlNbiq { regs, ring: DmaBuf::new(ring, ring_phys), layout, waiter, nch };
        for c in 0..nch {
            d.regs.wr_at(reg::ch::ARRAY, c, reg::ch::CTRL, 0);
        }
        d.regs.wr(reg::IRQ_PERIOD, IRQ_PERIOD_CLK);
        d.regs.wr(reg::IRQ_STATUS, 1);
        d.regs.wr(reg::CTRL, reg::ctrl::IRQ_EN.val(1));
        Ok(d)
    }

    pub fn layout(&self, ch: usize) -> RingLayout {
        self.layout[ch]
    }

    /// Program channel `ch` (disabled meanwhile; the others keep running)
    /// and enable it: source `src` (0 rx0, 1 rx1), NCO step `finc`. Its
    /// write pointer restarts at 0.
    pub fn program(&self, ch: usize, d: &NbiqDesign, src: u32, finc: u32) {
        let a = reg::ch::ARRAY;
        let r = &self.regs;
        r.wr_at(a, ch, reg::ch::CTRL, 0);
        r.wr_at(a, ch, reg::ch::FINC, finc);
        r.wr_at(a, ch, reg::ch::CIC, reg::ch::cic::R.val(d.r) | reg::ch::cic::CSHIFT.val(d.cshift));
        r.wr_at(a, ch, reg::ch::FIR, reg::ch::fir::NPAIRS.val(d.npairs as u32) | reg::ch::fir::OSHIFT.val(d.oshift));
        let l = self.layout[ch];
        r.wr_at(a, ch, reg::ch::RING_BASE, (self.ring.phys() + l.off as u64) as u32);
        r.wr_at(a, ch, reg::ch::RING_MASK, l.size - 1);
        for (i, h) in d.h.iter().enumerate() {
            r.wr_window(reg::COEF, ch, i, *h);
        }
        r.wr_at(a, ch, reg::ch::CTRL, reg::ch::ctrl::EN.val(1) | reg::ch::ctrl::SRC.val(src));
    }

    /// Retune a running channel (phase-continuous in the core). Returns the
    /// write pointer read right after the write: samples from about there
    /// on are at the new frequency.
    pub fn set_finc(&self, ch: usize, finc: u32) -> u32 {
        self.regs.wr_at(reg::ch::ARRAY, ch, reg::ch::FINC, finc);
        self.wptr(ch)
    }

    /// Change the source of a running channel (it restarts: WPTR 0).
    pub fn disable(&self, ch: usize) {
        self.regs.wr_at(reg::ch::ARRAY, ch, reg::ch::CTRL, 0);
    }

    pub fn wptr(&self, ch: usize) -> u32 {
        self.regs.rd_at(reg::ch::ARRAY, ch, reg::ch::WPTR)
    }

    pub fn drops(&self, ch: usize) -> u32 {
        self.regs.rd_at(reg::ch::ARRAY, ch, reg::ch::DROPS)
    }

    /// Copy ring bytes (offset relative to the channel's ring, 4-aligned,
    /// not wrapping) out of the uncached buffer.
    pub fn read(&self, ch: usize, off: u32, out: &mut [u8]) {
        let l = self.layout[ch];
        self.ring.copy_out(l.off + off as usize, out);
    }

    /// Wait for the next period (interrupt, at most `timeout`).
    pub fn wait(&mut self, timeout: Duration) -> Result<(), String> {
        match &mut self.waiter {
            Waiter::Uio(u) => {
                u.irq_enable().map_err(|e| e.to_string())?;
                u.wait_irq(Some(timeout)).map_err(|e| e.to_string())?;
                self.regs.wr(reg::IRQ_STATUS, 1);
            }
            Waiter::Fake(f) => f.tick(),
        }
        Ok(())
    }

    /// Disable every channel and the interrupt.
    pub fn stop(&self) {
        for c in 0..self.nch {
            self.regs.wr_at(reg::ch::ARRAY, c, reg::ch::CTRL, 0);
        }
        self.regs.wr(reg::CTRL, 0);
    }
}

impl<R: RegIo, B: RegIo> Drop for PlNbiq<R, B> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the engine needs from a core (boxed: board or simulated).
pub trait NbiqHw: Send {
    fn program(&mut self, ch: usize, d: &NbiqDesign, src: u32, finc: u32);
    fn set_finc(&mut self, ch: usize, finc: u32) -> u32;
    fn disable(&mut self, ch: usize);
    fn wptr(&mut self, ch: usize) -> u32;
    fn drops(&mut self, ch: usize) -> u32;
    fn ring_size(&self, ch: usize) -> u32;
    fn read(&mut self, ch: usize, off: u32, out: &mut [u8]);
    fn wait(&mut self, timeout: Duration) -> Result<(), String>;
}

impl<R: RegIo + Send, B: RegIo + Send> NbiqHw for PlNbiq<R, B> {
    fn program(&mut self, ch: usize, d: &NbiqDesign, src: u32, finc: u32) {
        PlNbiq::program(self, ch, d, src, finc)
    }
    fn set_finc(&mut self, ch: usize, finc: u32) -> u32 {
        PlNbiq::set_finc(self, ch, finc)
    }
    fn disable(&mut self, ch: usize) {
        PlNbiq::disable(self, ch)
    }
    fn wptr(&mut self, ch: usize) -> u32 {
        PlNbiq::wptr(self, ch)
    }
    fn drops(&mut self, ch: usize) -> u32 {
        PlNbiq::drops(self, ch)
    }
    fn ring_size(&self, ch: usize) -> u32 {
        self.layout[ch].size
    }
    fn read(&mut self, ch: usize, off: u32, out: &mut [u8]) {
        PlNbiq::read(self, ch, off, out)
    }
    fn wait(&mut self, timeout: Duration) -> Result<(), String> {
        PlNbiq::wait(self, timeout)
    }
}

/// Opens the core (board: UIO; tests / sim: the fake core).
pub type NbFactory = std::sync::Arc<dyn Fn() -> Result<Box<dyn NbiqHw>, String> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan() {
        let p = Plan::new(12e6).unwrap();
        assert_eq!((p.user.r, p.user.npairs), (125, 127));
        assert_eq!(p.overview.r, 10);
        assert!((p.overview.fout - 600e3).abs() < 1e-6);
        // 4 x 48 k x 128 + 600 k x (np + 1) <= 0.8 x 100 MHz
        assert_eq!(p.overview.npairs, 91);
        assert!(p.load <= PLAN_LOAD && p.load > 0.79, "{}", p.load);
        let l = ring_layout(4 << 20, 5).unwrap();
        assert_eq!(l[1], RingLayout { off: 512 << 10, size: 512 << 10 });
        assert_eq!(l[4], RingLayout { off: 2 << 20, size: 2 << 20 });
    }
}
