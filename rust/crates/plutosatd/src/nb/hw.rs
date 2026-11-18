//! Register-level driver of the PL narrowband IQ core (nbiq 2.x,
//! `regs/nbiq.toml`), the sequence of `plutosat nbiq` (plutosat-cli
//! `nbiq.rs`), generic over [`RegIo`] so it runs on the UIO maps and on the
//! simulated core ([`super::fake`]).
//!
//! The daemon's channel plan is fixed: the overview on channel 4 at 600
//! kS/s (R = 10), every other channel at 48 kS/s (R = 125) for the users
//! and the background tasks (an nbiq 2.1 core: channels 0..3 and 5..7; a
//! 2.0 core: 0..3). The FIR taps are allocated once for all channels of
//! the plan ([`allocate`]: the same pair count for each), so enabling,
//! retuning or disabling one channel never changes another one's
//! configuration: a channel is (re)programmed while only it is disabled,
//! and the NCO (FINC) is retuned phase-continuously while it runs.

use plutosat_dsp::nbiq::{allocate, design, fir_check, ring_layout, DesignOptions, NbiqDesign, NbiqLimits};
pub use plutosat_dsp::nbiq::{RingLayout, VERSION_2_1};
use plutosat_hw::{CoreDev, DmaBuf, RegIo, RegIoExt, Uio, UioMap};
use plutosat_regs::nbiq as reg;
use std::time::Duration;

pub const CLK_HZ: f64 = 100e6;
/// Channels of an nbiq 2.1 core (VERSION >= 0x0002_0100, INFO.CHANNELS 8).
pub const CHANNELS: usize = 8;
/// Channels of an nbiq 2.0 core (VERSION 0x0002_0000, INFO.CHANNELS 5).
pub const CHANNELS_2_0: usize = 5;
/// User and background channels of a 2.1 core (48 kS/s): all but the
/// overview.
pub const USER_CHANNELS: usize = CHANNELS - 1;
/// The overview channel.
pub const OVERVIEW_CH: usize = 4;
pub const USER_RATE: f64 = 48e3;
pub const OVERVIEW_RATE: f64 = 600e3;
/// Interrupt period: 10 ms.
pub const IRQ_PERIOD_CLK: u32 = 1_000_000;
pub const PERIOD: Duration = Duration::from_millis(10);

/// The user / background channels of a core with `nch` channels (all
/// but the overview), lowest first.
pub fn user_channels(nch: usize) -> Vec<usize> {
    (0..nch).filter(|&c| c != OVERVIEW_CH).collect()
}

/// The channel designs of the plan for a core with `nch` channels.
#[derive(Debug, Clone)]
pub struct Plan {
    pub user: NbiqDesign,
    pub overview: NbiqDesign,
    /// Channels of the core the plan is for (8, or 5 for a 2.0 core).
    pub nch: usize,
    /// FIR tap pairs of every channel ([`allocate`] over the plan).
    pub npairs: usize,
    /// FIR engine load with every channel of the plan running.
    pub load: f64,
}

impl Plan {
    /// Design for ADC rate `fs` and a core with `nch` channels: the
    /// overview and `nch - 1` channels at 48 kS/s, all with the tap pairs
    /// [`allocate`] gives the whole plan (12 MS/s: 95 pairs for 8
    /// channels, load 0.899; 112 for a 2.0 core's 5).
    pub fn new(fs: f64, nch: usize) -> Result<Plan, String> {
        let lim = NbiqLimits::default();
        if !(OVERVIEW_CH + 1..=lim.nch).contains(&nch) {
            return Err(format!("nbiq: no plan for {nch} channels"));
        }
        let fout = |rate: f64| -> Result<f64, String> {
            plutosat_dsp::nbiq::decimation_for(fs, rate, &lim).map(|r| fs / (2.0 * r as f64)).map_err(|e| e.0)
        };
        let (fu, fo) = (fout(USER_RATE)?, fout(OVERVIEW_RATE)?);
        let fouts: Vec<f64> = (0..nch).map(|c| if c == OVERVIEW_CH { fo } else { fu }).collect();
        let np = allocate(&fouts, &lim).map_err(|e| format!("nbiq: {e}"))?;
        let (load, _, ok) = fir_check(&fouts, &vec![np; nch], &lim);
        if !ok {
            return Err("nbiq: no FIR plan fits".into());
        }
        let opt = DesignOptions { npairs: Some(np), ..Default::default() };
        let user = design(fs, USER_RATE, &opt, &lim).map_err(|e| e.0)?;
        let overview = design(fs, OVERVIEW_RATE, &opt, &lim).map_err(|e| e.0)?;
        Ok(Plan { user, overview, nch, npairs: np, load })
    }

    pub fn design(&self, ch: usize) -> &NbiqDesign {
        if ch == OVERVIEW_CH {
            &self.overview
        } else {
            &self.user
        }
    }

    /// Where a FINC change of a user channel shows up after the write
    /// pointer, in output samples: the FIR's group delay ((2P - 1) / 2
    /// samples at 2 fout).
    pub fn fir_delay(&self) -> u64 {
        (2 * self.user.npairs as u64 - 1) / 4
    }
}

/// The core's channel count and address rule from VERSION and INFO.
pub fn core_channels(version: u32, info_channels: usize) -> Result<usize, String> {
    let need = if version >> 16 != 2 {
        None
    } else if version >= VERSION_2_1 {
        Some(CHANNELS)
    } else {
        Some(CHANNELS_2_0)
    };
    match need {
        Some(n) if info_channels >= n && n <= reg::ch::COUNT => Ok(n),
        _ => Err(format!(
            "nbiq: version {version:08x} with {info_channels} channels (the daemon needs 2.1 or later 2.x with {CHANNELS}, or 2.0 with {CHANNELS_2_0})"
        )),
    }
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
        let version = regs.read32(reg::CORE.version_offset);
        let info = regs.rd(reg::INFO);
        let nch = core_channels(version, reg::info::CHANNELS.get(info) as usize)?;
        // the ring layout and address rule follow the version (2.0: 5 channels)
        let layout = ring_layout(ring.size(), ring_phys, version, nch)?;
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
    /// Channels the daemon uses on this core (8, or 5 on a 2.0 core).
    fn channels(&self) -> usize;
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
    fn channels(&self) -> usize {
        self.nch
    }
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
        let p = Plan::new(12e6, CHANNELS).unwrap();
        assert_eq!((p.user.r, p.user.npairs), (125, 95));
        assert_eq!((p.overview.r, p.overview.npairs), (10, 95));
        assert!((p.overview.fout - 600e3).abs() < 1e-6);
        // 7 x 48 k x 96 + 600 k x 96 <= 0.9 x 100 MHz (nbiq -P: load 0.898560)
        assert!((p.load - 0.89856).abs() < 1e-9, "{}", p.load);
        assert_eq!(p.fir_delay(), 47);
        // a 2.0 core: 4 x 48 k + 600 k
        let p = Plan::new(12e6, CHANNELS_2_0).unwrap();
        assert_eq!((p.user.npairs, p.overview.npairs), (112, 112));
        assert!(p.load <= 0.9);
        assert!(Plan::new(12e6, 4).is_err() && Plan::new(12e6, 9).is_err());
        assert_eq!(user_channels(8), vec![0, 1, 2, 3, 5, 6, 7]);
        assert_eq!(user_channels(5), vec![0, 1, 2, 3]);
    }

    #[test]
    fn versions() {
        assert_eq!(core_channels(0x0002_0100, 8), Ok(8));
        assert_eq!(core_channels(0x0002_0105, 8), Ok(8));
        assert_eq!(core_channels(0x0002_0000, 5), Ok(5));
        assert!(core_channels(0x0002_0100, 5).is_err(), "2.1 needs 8 channels");
        assert!(core_channels(0x0001_0000, 4).is_err());
        assert!(core_channels(0x0003_0000, 8).is_err());
    }
}
