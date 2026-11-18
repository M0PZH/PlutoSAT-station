//! Register-level driver of the PL DVB-S2 receiver (`dvbs2_rx_axi`), the
//! sequence of `plutosat rx` (plutosat-cli `rx.rs`) and of dvbs2-rx 2.0
//! (`dvbs2/sw/dvbs2_rx.c`), generic over [`RegIo`] so it runs on the UIO
//! maps and on the simulated core ([`super::fake`]) alike.
//!
//! RX core 2.0 (VERSION >= 0x0002_0000) runs two receive slots: slot s's
//! register bank at 0x100 s holds the 1.x map for the slot, the shared
//! registers (receiver reset, the LLR queue, the snapshot buffer) are at
//! 0x200, and both slots' decoded frames come through one DMA stream, the
//! slot in header bit 55. A 1.x core has slot 0 only, at the same offsets
//! as 2.0's slot 0 bank, and no shared bank.
//!
//! One owner of the device: [`RxDevice`] opens (and locks) the UIO device
//! when the first slot starts and closes it when the last one stops (so
//! the `plutosat rx` CLI can use it in between). Each slot thread holds a
//! [`SlotRx`], the slot's [`RxHw`]: it loads, resets, enables and reads its
//! own bank only, so a slot starts, restarts and stops without touching the
//! other. The DMA ring belongs to the device: whichever slot polls takes
//! the completed packets in order and keeps those of the other slot in that
//! slot's queue (bounded) until it polls. The device also shares the
//! constellation snapshot buffer between the slots (they take turns) and
//! keeps the LLR queue's iteration cap (LLRQ_CFG, docs/rx2_design.md 6.2)
//! and the combined symbol-rate limit for the slots running.

use plutosat_dsp::dvbs2::rx::{
    core_slots, llrq_cfg, snap_point, LlrqRegs, MODCOD_SHORT, PacketHeader, PlsRegs, RxSetup, StatusRegs, SYM_RATE_TOTAL_MAX, VERSION_SLOTS,
};
use plutosat_dsp::modcod::Modcod;
use plutosat_hw::{AxiDmac, CoreDev, DmaBuf, RegIo, RegIoExt, RxRing, Uio, UioMap};
use plutosat_regs::dvbs2_rx as reg;
use plutosat_regs::dvbs2_rx::slot as sl;
use plutosat_regs::Reg;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// Packet buffers of the DMA ring.
pub const RING_PKTS: usize = 64;
pub const PKT_BYTES: usize = reg::PKT_BYTES as usize;
/// Receive slots of a two-slot core.
pub const RX_SLOTS: usize = reg::SLOTS as usize;
/// Packets of a slot that wait for its thread's next poll at most (about
/// a second at the highest frame rate); older ones are dropped.
const QUEUE_MAX: usize = 64;
/// A constellation capture that has not completed by then is given up
/// (the other slot gets the buffer).
const SNAP_TIMEOUT: Duration = Duration::from_secs(2);

/// What the slot thread needs from its receive slot.
pub trait RxHw: Send {
    /// Load the configuration and start the slot (its soft reset: the
    /// slot's counters restart from 0; on a 1.x core the core's, and the
    /// DMA restarts too).
    fn start(&mut self, s: &RxSetup) -> Result<(), String>;
    /// Disable the slot (the other one runs on).
    fn stop(&mut self);
    /// Move the running slot's DDC NCO (DDC_FINC, one register write: the
    /// RX core's DDC adds the increment to its phase accumulator, which
    /// only the slot's reset clears, so the change is phase-continuous).
    fn set_ddc_finc(&mut self, finc: u32);
    fn status(&self) -> StatusRegs;
    /// The core's VERSION register.
    fn version(&self) -> u32;
    /// PLS_DATA (the last confident decode of a data header) on a core
    /// with the PLS decoder (>= 1.2), else None. One register read: cheap
    /// enough for every poll.
    fn pls_data(&self) -> Option<u32>;
    /// Copy the slot's oldest completed DMA packet into `out` (header +
    /// BBFRAME, [`PacketHeader::copy_bytes`] long). Packets of the
    /// configuration before the last start are dropped and counted
    /// ([`RxHw::stale`]): on core 2.0 a slot's restart does not reset the
    /// shared DMA ring, so packets completed before it may still wait there
    /// (the core drops the slot's frames and packets from before its reset
    /// that had not reached the DMA).
    fn poll_packet(&mut self, out: &mut [u8]) -> Result<Option<usize>, String>;
    /// If the slot's constellation capture is complete: read it into `out`;
    /// then arm a new one (when the shared buffer is the slot's turn).
    /// Returns whether `out` was filled.
    fn snapshot(&mut self, raw: bool, out: &mut Vec<(i16, i16)>) -> bool;
    /// Packets dropped as stale (see [`RxHw::poll_packet`]) since the
    /// slot was opened.
    fn stale(&self) -> u64 {
        0
    }
    /// The LLR queue's configuration in effect (LLRQ_CFG: QHI, MAX_IT_LO),
    /// None without the queue (1.x).
    fn llrq_cfg(&self) -> Option<u32> {
        None
    }
}

/// The location of the LLR queue's DDR region (UIO map3 of a 2.0 device
/// tree).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LlrqRegion {
    pub addr: u64,
    pub size: usize,
}

/// The snapshot buffer's turns.
#[derive(Default)]
struct Snap {
    /// The slot whose capture is armed, since when.
    owner: Option<(usize, Instant)>,
    /// The slot that read the last capture.
    last: Option<usize>,
    /// A slot asked while the buffer was the other's.
    want: [bool; RX_SLOTS],
}

/// The opened receiver core: registers `R`, axi_dmac `D`, DMA buffer `B`.
pub struct RxDev<R: RegIo, D: RegIo, B: RegIo> {
    regs: R,
    ring: RxRing<D, B>,
    /// Keeps the core's UIO device (and its flock) open.
    _uio: Option<Uio>,
    version: u32,
    /// Receive slots of the core (2 from 2.0).
    slots: usize,
    /// A handle exists for the slot.
    open: [bool; RX_SLOTS],
    /// The slot runs: its MODCOD, pilots and symbol rate (the iteration
    /// budget and the combined rate limit).
    run: [Option<(Modcod, bool, f64)>; RX_SLOTS],
    /// Packets of a slot taken from the ring by the other slot's poll.
    queue: [VecDeque<Vec<u8>>; RX_SLOTS],
    snap: Snap,
    /// LLRQ_CFG as written (2.0).
    llrq_cfg: Option<u32>,
    /// Packets of a slot not running (none should come).
    pub stray: u64,
}

pub type BoardDev = RxDev<UioMap, UioMap, UioMap>;

fn sleep_us(us: u64) {
    std::thread::sleep(Duration::from_micros(us));
}

/// Open the board's `dvbs2-rx` UIO device (exclusively locked).
pub fn open_board() -> Result<BoardDev, String> {
    let dev = CoreDev::open(&reg::CORE).map_err(|e| e.to_string())?;
    let dmac = dev.map("dmac").map_err(|e| e.to_string())?;
    let buf = dev.map("buffer").map_err(|e| e.to_string())?;
    let phys = buf.phys();
    let llrq = dev.map_info("llrq").ok().map(|m| LlrqRegion { addr: m.addr, size: m.size });
    let CoreDev { uio, regs, .. } = dev;
    RxDev::new(regs, dmac, buf, phys, llrq, Some(uio))
}

/// The board's receiver core VERSION, read without taking the lock (None:
/// no `dvbs2-rx` device or no core answering).
pub fn probe_board_version() -> Option<u32> {
    let root = plutosat_hw::SysRoot::default();
    let uio = Uio::open_in(&root, reg::CORE.uio, plutosat_hw::LockMode::None).ok()?;
    let regs = uio.map(0).ok()?;
    // slot 0's bank: VERSION / ID at 0x000 / 0x004 on 1.x and 2.0 alike
    (regs.read32(sl::at(0, sl::ID)) == reg::CORE.id_value).then(|| regs.read32(sl::at(0, sl::VERSION)))
}

impl<R: RegIo, D: RegIo, B: RegIo> RxDev<R, D, B> {
    /// Check the core and take the DMA. A two-slot core needs the LLR
    /// queue's region (`llrq`): the queue is set up (LLRQ_BASE, LLRQ_CFG),
    /// the whole receiver reset and the DMA started here; a 1.x core starts
    /// its DMA with the slot.
    pub fn new(regs: R, dmac: D, buf: B, buf_phys: u64, llrq: Option<LlrqRegion>, uio: Option<Uio>) -> Result<Self, String> {
        if buf.size() < RING_PKTS * PKT_BYTES {
            return Err(format!("DMA buffer too small ({} bytes)", buf.size()));
        }
        // slot 0's bank: ID and VERSION at 0x004 / 0x000 on 1.x and 2.0 alike
        let id = regs.read32(sl::at(0, sl::ID));
        if id != reg::CORE.id_value {
            return Err(format!("dvbs2-rx core not found (ID {id:08x})"));
        }
        let version = regs.read32(sl::at(0, sl::VERSION));
        let slots = core_slots(version);
        if slots == 0 {
            return Err(format!("dvbs2-rx core version {version:08x} is not supported by this plutosatd (2.x at most)"));
        }
        let mut ring =
            RxRing::new(AxiDmac::new(dmac), DmaBuf::new(buf, buf_phys), PKT_BYTES, RING_PKTS).map_err(|e| e.to_string())?;
        let mut llrq_cfg_w = None;
        if slots == 2 {
            // the LLR queue writes into its DDR region: only with the region
            // reserved (LLRQ_BASE 0 = queue off, nothing decoded)
            let q = llrq.filter(|q| q.size >= reg::LLRQ_BYTES as usize && q.addr % reg::LLRQ_BYTES as u64 == 0 && q.addr < 1 << 32);
            let Some(q) = q else {
                return Err("the two-slot receiver (RX core 2.0) needs the device tree's 2 MB LLR queue region \
                     (dvbs2-rx map3, dvbs2-llr-buffer; deploy.sh --boot)"
                    .into());
            };
            regs.wr(reg::LLRQ_BASE, q.addr as u32);
            let c = llrq_cfg(&[]);
            regs.wr(reg::LLRQ_CFG, c);
            llrq_cfg_w = Some(c);
            // the whole receiver: both slots, the decoders, the queue (its
            // ring layout takes effect here), the packet buffer
            regs.wr(reg::CTRL, reg::ctrl::RESET.val(1));
            sleep_us(10);
            ring.start().map_err(|e| e.to_string())?;
        }
        Ok(RxDev {
            regs,
            ring,
            _uio: uio,
            version,
            slots,
            open: [false; RX_SLOTS],
            run: [None; RX_SLOTS],
            queue: Default::default(),
            snap: Snap::default(),
            llrq_cfg: llrq_cfg_w,
            stray: 0,
        })
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    /// Receive slots of the core.
    pub fn slots(&self) -> usize {
        self.slots
    }

    fn v2(&self) -> bool {
        self.slots == 2
    }

    fn srd(&self, s: usize, r: Reg) -> u32 {
        self.regs.rd_at(sl::ARRAY, s, r)
    }

    fn swr(&self, s: usize, r: Reg, v: u32) {
        self.regs.wr_at(sl::ARRAY, s, r, v)
    }

    /// LLRQ_CFG for the slots running (live: QHI and MAX_IT_LO).
    fn update_llrq_cfg(&mut self) {
        if !self.v2() {
            return;
        }
        let used: Vec<(Modcod, bool, f64)> = self.run.iter().flatten().copied().collect();
        let c = llrq_cfg(&used);
        if self.llrq_cfg != Some(c) {
            self.regs.wr(reg::LLRQ_CFG, c);
            self.llrq_cfg = Some(c);
        }
    }

    fn start_slot(&mut self, s: usize, x: &RxSetup) -> Result<(), String> {
        let version = self.version;
        x.check_version(version).map_err(|e| e.0)?;
        let modcod = Modcod::from_code(x.modcod_reg & 0x1F, x.modcod_reg & MODCOD_SHORT != 0)
            .ok_or_else(|| format!("MODCOD register {:#x}", x.modcod_reg))?;
        let pilots = x.modcod_reg & 0x100 != 0;
        // the shared timing engine: both slots' symbol rates together
        let other: f64 = (0..RX_SLOTS).filter(|&o| o != s).filter_map(|o| self.run[o].map(|r| r.2)).sum();
        if other > 0.0 && other + x.sym_rate > SYM_RATE_TOTAL_MAX {
            return Err(sym_rate_total_error(s, x.sym_rate, other));
        }
        // the slot's soft reset (1.x: the core's); its settings are static
        // while it runs, so load them in the reset
        self.swr(s, sl::CTRL, sl::ctrl::RESET.val(1));
        sleep_us(10);
        self.swr(s, sl::MODCOD, x.modcod_reg);
        self.swr(s, sl::GOLD_XA, x.gold_xa);
        self.swr(s, sl::GOLD_XB, x.gold_xb);
        self.swr(s, sl::DDC_FINC, x.ddc_finc);
        // DDC_CFG: FIR decimation D | taps << 8 | shift << 24; the CIC
        // (total decimation R x D) exists from core 1.1 on
        self.swr(s, sl::DDC_CFG, x.ddc_cfg);
        if RxSetup::has_cic_register(version) {
            self.swr(s, sl::DDC_CIC, x.ddc_cic);
        }
        self.swr(s, sl::DDC_COEF_ADDR, 0);
        for w in &x.ddc_words {
            self.swr(s, sl::DDC_COEF_DATA, sl::ddc_coef_data::DATA.val(*w));
        }
        self.swr(s, sl::RRC_COEF_ADDR, 0);
        for w in &x.rrc_words {
            self.swr(s, sl::RRC_COEF_DATA, sl::rrc_coef_data::DATA.val(*w));
        }
        self.swr(s, sl::TIMING_GAINS, x.timing_gains);
        self.swr(s, sl::FS_THRESH, x.fs_thresh);
        self.swr(s, sl::PLL_KP, x.pll_kp);
        self.swr(s, sl::PLL_KI, x.pll_ki);
        self.swr(s, sl::LDPC_MAX_IT, x.ldpc_max_it);
        // the timing integrator's start value (core 1.2): taken at the soft reset below
        if RxSetup::has_timing_integ(version) {
            self.swr(s, sl::TIMING_INTEG, x.timing_integ0 as u32);
        }
        // the PLS decoder's frequency grid (core 1.2), if not the default
        if let (Some(v), true) = (x.pls_cfg, RxSetup::has_pls(version)) {
            self.swr(s, sl::PLS_CFG, v);
        }
        if !self.v2() {
            // one slot: the DMA restarts with it (reset the controller, queue transfers)
            self.ring.start().map_err(|e| e.to_string())?;
        }
        self.run[s] = Some((modcod, pilots, x.sym_rate));
        self.update_llrq_cfg();
        // soft reset again so the slot starts with the new configuration
        self.swr(s, sl::CTRL, sl::ctrl::RESET.val(1));
        sleep_us(10);
        self.swr(s, sl::CTRL, sl::ctrl::ENABLE.val(1));
        self.queue[s].clear();
        // the first constellation capture
        self.snap.want[s] = true;
        Ok(())
    }

    fn stop_slot(&mut self, s: usize) {
        self.swr(s, sl::CTRL, 0);
        if !self.v2() {
            self.ring.dmac.stop();
        }
        self.run[s] = None;
        self.queue[s].clear();
        self.snap.want[s] = false;
        if self.snap.owner.is_some_and(|(o, _)| o == s) {
            self.snap.owner = None;
        }
        self.update_llrq_cfg();
    }

    fn status(&self, s: usize) -> StatusRegs {
        let r = |x: Reg| self.srd(s, x);
        StatusRegs {
            fs_state: r(sl::FS_STATE),
            fs_found: r(sl::FS_FOUND),
            fs_flywheel: r(sl::FS_FLYWHEEL),
            fs_lost: r(sl::FS_LOST),
            freq: r(sl::FREQ),
            amp: r(sl::AMP),
            energy: r(sl::ENERGY),
            agc_gain: r(sl::AGC_GAIN),
            frames: r(sl::FRAMES),
            ldpc_frames: r(sl::LDPC_FRAMES),
            ldpc_failed: r(sl::LDPC_FAILED),
            pkt_dropped: r(sl::PKT_DROPPED),
            carrier_acq: r(sl::CARRIER_ACQ),
            carrier_retype: r(sl::CARRIER_RETYPE),
            bch: r(sl::BCH),
            raw_err: r(sl::RAW_ERR),
            raw_bits: r(sl::RAW_BITS),
            bch_biterr: r(sl::BCH_BITERR),
            in_ovf: r(sl::IN_OVERFLOWS),
            ddc_dropped: r(sl::DDC_DROPPED),
            pls: RxSetup::has_pls(self.version).then(|| PlsRegs {
                last: r(sl::PLS_LAST),
                data: r(sl::PLS_DATA),
                freq: r(sl::PLS_FREQ),
                best: r(sl::PLS_BEST),
                second: r(sl::PLS_SECOND),
                diff: r(sl::PLS_DIFF),
                seen: r(sl::PLS_SEEN),
                skipped: r(sl::PLS_SKIPPED),
            }),
            llrq: self.v2().then(|| LlrqRegs {
                stat: self.regs.rd(reg::LLRQ_STAT),
                dropped: r(sl::LLRQ_DROPPED),
                axi_err: self.regs.rd(reg::LLRQ_AXI_ERR),
            }),
        }
    }

    /// The oldest packet for slot `s`: its queue, then the ring (the other
    /// slot's packets go to its queue).
    fn poll(&mut self, s: usize, out: &mut [u8]) -> Result<Option<usize>, String> {
        if let Some(p) = self.queue[s].pop_front() {
            let n = p.len().min(out.len());
            out[..n].copy_from_slice(&p[..n]);
            return Ok(Some(n));
        }
        for _ in 0..2 * RING_PKTS {
            self.ring.fill().map_err(|e| e.to_string())?;
            let Some(off) = self.ring.poll() else { return Ok(None) };
            // uncached device memory: copy out with aligned words, work on the copy
            let h = PacketHeader::from_u64(self.ring.buf.read_u64(off));
            let n = h.copy_bytes().min(out.len());
            let ps = if self.v2() { h.slot as usize } else { 0 };
            if ps == s {
                self.ring.buf.copy_out(off, &mut out[..n]);
                self.ring.release().map_err(|e| e.to_string())?;
                return Ok(Some(n));
            }
            if self.run[ps].is_some() {
                let mut p = vec![0u8; n];
                self.ring.buf.copy_out(off, &mut p);
                if self.queue[ps].len() >= QUEUE_MAX {
                    self.queue[ps].pop_front();
                }
                self.queue[ps].push_back(p);
            } else {
                self.stray += 1;
            }
            self.ring.release().map_err(|e| e.to_string())?;
        }
        Ok(None)
    }

    /// The shared snapshot buffer, for slot `s`.
    fn snapshot(&mut self, s: usize, raw: bool, out: &mut Vec<(i16, i16)>) -> bool {
        let mut got = false;
        if let Some((o, t)) = self.snap.owner {
            if o != s {
                // the other slot's capture (given up when it takes too long)
                self.snap.want[s] = true;
                if t.elapsed() < SNAP_TIMEOUT && self.run[o].is_some() {
                    return false;
                }
                self.snap.owner = None;
            } else {
                let st = self.srd(s, sl::SNAP_CTRL);
                let (busy, done) = (sl::snap_ctrl::BUSY.get(st), sl::snap_ctrl::DONE.get(st));
                if busy == 0 && done == 1 {
                    self.swr(s, sl::SNAP_ADDR, 0);
                    out.clear();
                    for _ in 0..reg::SNAP_SYMBOLS {
                        out.push(snap_point(self.srd(s, sl::SNAP_DATA)));
                    }
                    got = true;
                    self.snap.last = Some(s);
                    self.snap.owner = None;
                } else if t.elapsed() < SNAP_TIMEOUT {
                    return false;
                } else {
                    self.snap.owner = None;
                }
            }
        }
        // the buffer is free: the other slot's turn if it asked and this one
        // had the last capture
        let o = (0..self.slots).find(|&o| o != s && self.run[o].is_some() && self.snap.want[o]);
        if o.is_some() && self.snap.last == Some(s) {
            self.snap.want[s] = true;
            return got;
        }
        // (writing the slot's bank's SNAP_CTRL selects the slot)
        self.swr(s, sl::SNAP_CTRL, sl::snap_ctrl::ARM.val(1) | sl::snap_ctrl::SOURCE.val(raw as u32));
        self.snap.owner = Some((s, Instant::now()));
        self.snap.want[s] = false;
        got
    }
}

/// The error of a slot start that would exceed the combined symbol rate.
pub fn sym_rate_total_error(s: usize, sr: f64, other: f64) -> String {
    format!(
        "rx{s} at {sr:.0} S/s with rx{} at {other:.0} S/s: the symbol rates together ({:.0} S/s) exceed the receiver's {SYM_RATE_TOTAL_MAX:.0} S/s",
        1 - s,
        sr + other
    )
}

impl<R: RegIo, D: RegIo, B: RegIo> Drop for RxDev<R, D, B> {
    fn drop(&mut self) {
        // leave the receiver idle
        if self.v2() {
            self.regs.wr(reg::CTRL, 0);
            for s in 0..RX_SLOTS {
                self.swr(s, sl::CTRL, 0);
            }
        } else {
            self.swr(0, sl::CTRL, 0);
        }
        self.ring.dmac.stop();
    }
}

type Opener<R, D, B> = Box<dyn Fn() -> Result<RxDev<R, D, B>, String> + Send + Sync>;

/// The receiver device shared by the slots: opened when the first slot
/// opens, closed (and unlocked) when the last slot handle is dropped.
pub struct RxDevice<R: RegIo, D: RegIo, B: RegIo> {
    opener: Opener<R, D, B>,
    cur: Mutex<Weak<Mutex<RxDev<R, D, B>>>>,
}

pub type BoardDevice = RxDevice<UioMap, UioMap, UioMap>;

impl<R: RegIo + Send + 'static, D: RegIo + Send + 'static, B: RegIo + Send + 'static> RxDevice<R, D, B> {
    pub fn new(opener: impl Fn() -> Result<RxDev<R, D, B>, String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(RxDevice { opener: Box::new(opener), cur: Mutex::new(Weak::new()) })
    }

    /// A handle on slot `s` (opens the device if no slot has it).
    pub fn open_slot(&self, s: usize) -> Result<SlotRx<R, D, B>, String> {
        let mut cur = self.cur.lock().unwrap();
        let dev = match cur.upgrade() {
            Some(d) => d,
            None => {
                let d = Arc::new(Mutex::new((self.opener)()?));
                *cur = Arc::downgrade(&d);
                d
            }
        };
        let version = {
            let mut g = dev.lock().unwrap();
            if s >= g.slots {
                return Err(format!(
                    "rx{s} is not available with this receiver core (version {:08x}): two receive slots need RX core 2.0 ({VERSION_SLOTS:08x})",
                    g.version
                ));
            }
            if g.open[s] {
                return Err(format!("rx{s} is already open"));
            }
            g.open[s] = true;
            g.version
        };
        Ok(SlotRx { dev, s, running: false, loaded: None, stale: 0, version })
    }

    /// The slot thread's factory for slot `s`.
    pub fn factory(self: &Arc<Self>, s: usize) -> super::slot::HwFactory {
        let d = self.clone();
        Arc::new(move || d.open_slot(s).map(|r| Box::new(r) as Box<dyn RxHw>))
    }

    /// Whether the device is open (a slot holds it).
    pub fn is_open(&self) -> bool {
        self.cur.lock().unwrap().strong_count() > 0
    }
}

impl BoardDevice {
    pub fn board() -> Arc<BoardDevice> {
        RxDevice::new(open_board)
    }
}

/// One receive slot of the shared receiver device.
pub struct SlotRx<R: RegIo, D: RegIo, B: RegIo> {
    dev: Arc<Mutex<RxDev<R, D, B>>>,
    s: usize,
    running: bool,
    /// The MODCOD, pilots and frame size loaded (packets tagged otherwise
    /// are stale).
    loaded: Option<(u8, bool, bool)>,
    stale: u64,
    version: u32,
}

impl<R: RegIo, D: RegIo, B: RegIo> SlotRx<R, D, B> {
    fn dev(&self) -> MutexGuard<'_, RxDev<R, D, B>> {
        self.dev.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn slot(&self) -> usize {
        self.s
    }

    /// Packets of a slot not running taken from the ring.
    pub fn stray(&self) -> u64 {
        self.dev().stray
    }
}

impl<R: RegIo + Send, D: RegIo + Send, B: RegIo + Send> RxHw for SlotRx<R, D, B> {
    fn start(&mut self, x: &RxSetup) -> Result<(), String> {
        let s = self.s;
        let r = self.dev().start_slot(s, x);
        self.running = r.is_ok();
        self.loaded = r.is_ok().then_some(((x.modcod_reg & 0x1F) as u8, x.modcod_reg & 0x100 != 0, x.modcod_reg & MODCOD_SHORT != 0));
        r
    }

    fn set_ddc_finc(&mut self, finc: u32) {
        if self.running {
            let s = self.s;
            self.dev().swr(s, sl::DDC_FINC, finc);
        }
    }

    fn stop(&mut self) {
        let s = self.s;
        self.dev().stop_slot(s);
        self.running = false;
        self.loaded = None;
    }

    fn status(&self) -> StatusRegs {
        self.dev().status(self.s)
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn pls_data(&self) -> Option<u32> {
        RxSetup::has_pls(self.version).then(|| self.dev().srd(self.s, sl::PLS_DATA))
    }

    fn poll_packet(&mut self, out: &mut [u8]) -> Result<Option<usize>, String> {
        if !self.running {
            return Ok(None);
        }
        loop {
            let s = self.s;
            let Some(n) = self.dev().poll(s, out)? else { return Ok(None) };
            // the frame's own MODCOD / pilots (core >= 1.5; 1.x: the
            // configured ones): one of the configuration before the last
            // start is stale (completed into the ring before the restart)
            let h = PacketHeader::parse(&out[..8]);
            if h.magic == reg::HDR_MAGIC as u8 && self.loaded.is_some_and(|l| l != (h.modcod, h.pilots, h.short)) {
                self.stale += 1;
                continue;
            }
            return Ok(Some(n));
        }
    }

    fn snapshot(&mut self, raw: bool, out: &mut Vec<(i16, i16)>) -> bool {
        let s = self.s;
        self.running && self.dev().snapshot(s, raw, out)
    }

    fn stale(&self) -> u64 {
        self.stale
    }

    fn llrq_cfg(&self) -> Option<u32> {
        self.dev().llrq_cfg
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> Drop for SlotRx<R, D, B> {
    fn drop(&mut self) {
        let s = self.s;
        let running = self.running;
        let mut d = self.dev();
        if running {
            d.stop_slot(s);
        }
        d.open[s] = false;
    }
}

/// Modulation error ratio of a snapshot (decision directed), dB: QPSK, or
/// 8PSK ([`psk8_mer_db`]).
pub fn mer_db(pts: &[(i16, i16)], psk8: bool) -> Option<f64> {
    if psk8 {
        psk8_mer_db(pts)
    } else {
        qpsk_mer_db(pts)
    }
}

/// Modulation error ratio of an 8PSK snapshot (decision directed: the
/// nearest of the 8 points k pi / 4 on the mean radius; header and pilot
/// symbols, pi/2-BPSK at odd multiples of pi / 4, are 8PSK points too), dB.
pub fn psk8_mer_db(pts: &[(i16, i16)]) -> Option<f64> {
    if pts.len() < 16 {
        return None;
    }
    let r = pts.iter().map(|&(i, q)| (i as f64).hypot(q as f64)).sum::<f64>() / pts.len() as f64;
    if r <= 0.0 {
        return None;
    }
    let step = std::f64::consts::FRAC_PI_4;
    let (mut sig, mut err) = (0.0, 0.0);
    for &(i, q) in pts {
        let (i, q) = (i as f64, q as f64);
        let ph = (q.atan2(i) / step).round() * step;
        let (ri, rq) = (r * ph.cos(), r * ph.sin());
        sig += r * r;
        err += (i - ri).powi(2) + (q - rq).powi(2);
    }
    (err > 0.0).then(|| 10.0 * (sig / err).log10()).or(Some(99.0))
}

/// Modulation error ratio of a QPSK snapshot (decision directed), dB.
pub fn qpsk_mer_db(pts: &[(i16, i16)]) -> Option<f64> {
    if pts.len() < 16 {
        return None;
    }
    let a = pts.iter().map(|&(i, q)| (i as f64).abs() + (q as f64).abs()).sum::<f64>() / (2.0 * pts.len() as f64);
    if a <= 0.0 {
        return None;
    }
    let (mut sig, mut err) = (0.0, 0.0);
    for &(i, q) in pts {
        let (i, q) = (i as f64, q as f64);
        let (ri, rq) = (a * i.signum(), a * q.signum());
        sig += ri * ri + rq * rq;
        err += (i - ri).powi(2) + (q - rq).powi(2);
    }
    (err > 0.0).then(|| 10.0 * (sig / err).log10()).or(Some(99.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mer_of_8psk_and_qpsk() {
        // noise-free points, then a known error: MER = signal / error power
        let r = 5000.0f64;
        let p8: Vec<(i16, i16)> = (0..1024).map(|k| {
            let ph = (k % 8) as f64 * std::f64::consts::FRAC_PI_4 + if k % 2 == 0 { 0.0 } else { 0.05 };
            ((r * ph.cos()).round() as i16, (r * ph.sin()).round() as i16)
        }).collect();
        let m = psk8_mer_db(&p8).unwrap();
        // half the points 0.05 rad off: error power 0.5 x (2 sin(0.025))^2 r^2
        let want = -10.0 * (0.5 * (2.0 * 0.025f64.sin()).powi(2)).log10();
        assert!((m - want).abs() < 0.2, "{m} {want}");
        // the QPSK estimate of 8PSK points is far off; 8PSK of QPSK points is fine
        assert!(qpsk_mer_db(&p8).unwrap() < 10.0);
        let p4: Vec<(i16, i16)> = (0..1024).map(|k| ([3000, -3000][k % 2], [3000, -3000][(k / 2) % 2])).collect();
        assert!(mer_db(&p4, true).unwrap() > 60.0);
        assert_eq!(mer_db(&p4, false), Some(99.0));
    }
    use crate::rx::fake::{FakeRxDevice, FakeSignal, TsSource};

    fn sig(sym_rate: f64, offset_hz: f64, modcod: &str) -> FakeSignal {
        FakeSignal {
            modcod: modcod.parse().unwrap(),
            pilots: false,
            sym_rate,
            gold: 0,
            offset_hz,
            esn0_db: 9.0,
            adc_rate: 12e6,
            ts: TsSource::Null,
        }
    }

    fn setup(sym_rate: f64, offset_hz: f64, modcod: &str) -> RxSetup {
        let c = crate::config::RxConfig { sym_rate, offset_hz, ..Default::default() };
        c.rx_params(12e6, modcod.parse().unwrap(), false).setup().unwrap()
    }

    #[test]
    fn timing_integrator_written_on_core_1_2() {
        for version in [0x0001_0402, VERSION_SLOTS] {
            let fake = FakeRxDevice::new(sig(333000.0, 0.0, "qpsk1/2"));
            fake.set_version(version);
            let c = crate::config::RxConfig { sym_rate: 333000.0, ..Default::default() };
            let s = c.rx_params(12e6, Modcod::DEFAULT, false).setup().unwrap();
            assert_eq!(s.timing_integ0, 33588);
            let dev = fake.device();
            let mut hw = dev.open_slot(0).unwrap();
            hw.start(&s).unwrap();
            let w = fake.regs().writes();
            let integ = sl::at(0, sl::TIMING_INTEG);
            assert!(w.contains(&(integ, 33588)));
            let i = w.iter().position(|x| x.0 == integ);
            let last_reset = w.iter().rposition(|x| x.0 == sl::at(0, sl::CTRL) && x.1 == sl::ctrl::RESET.val(1));
            assert!(i < last_reset, "before the soft reset");
            if version < VERSION_SLOTS {
                // a 1.x core: nothing written beyond slot 0's bank (a 1.x
                // core aliases 0x1xx / 0x2xx onto it)
                assert!(w.iter().all(|x| x.0 < 0x100), "{:x?}", w.iter().filter(|x| x.0 >= 0x100).collect::<Vec<_>>());
                assert!(dev.open_slot(1).err().unwrap().contains("RX core 2.0"));
            }
        }
    }

    #[test]
    fn two_slots_share_the_device() {
        let fake = FakeRxDevice::new(sig(1e6, -2e6, "qpsk1/2"));
        fake.add_signal(sig(333e3, 1.5e6, "qpsk3/4"));
        let dev = fake.device();
        assert!(!dev.is_open());
        let mut a = dev.open_slot(0).unwrap();
        // the device's set-up: the LLR queue at map3, the receiver reset
        let w = fake.regs().writes();
        assert!(w.contains(&(reg::LLRQ_BASE.offset, 0x3E80_0000)), "{w:x?}");
        let rst = w.iter().position(|x| *x == (reg::CTRL.offset, reg::ctrl::RESET.val(1))).unwrap();
        assert!(w.iter().position(|x| x.0 == reg::LLRQ_BASE.offset).unwrap() < rst);
        assert!(dev.open_slot(0).is_err(), "one handle per slot");
        let mut b = dev.open_slot(1).unwrap();
        a.start(&setup(1e6, -2e6, "qpsk1/2")).unwrap();
        // 1 MS/s + 1.5 MS/s: over the combined limit
        let e = b.start(&setup(1.5e6, 1.5e6, "qpsk3/4")).unwrap_err();
        assert!(e.contains("together"), "{e}");
        b.start(&setup(333333.0, 1.5e6, "qpsk3/4")).unwrap();
        assert!(fake.slot_enabled(0) && fake.slot_enabled(1));
        // the iteration cap follows the slots running
        let cfg = a.llrq_cfg().unwrap();
        assert_eq!((cfg & 0x1F, (cfg >> 8) & 0x3F), (16, 3));
        // both slots get their own frames
        let mut pkt = vec![0u8; PKT_BYTES];
        let mut got = [0u32; 2];
        let t0 = Instant::now();
        while (got[0] < 5 || got[1] < 3) && t0.elapsed() < Duration::from_secs(5) {
            for (k, h) in [&mut a, &mut b].into_iter().enumerate() {
                while let Some(n) = h.poll_packet(&mut pkt).unwrap() {
                    let ph = PacketHeader::parse(&pkt[..n]);
                    assert_eq!(ph.slot as usize, k);
                    assert_eq!(ph.modcod as u32, if k == 0 { 4 } else { 7 });
                    assert!(ph.bch_ok);
                    got[k] += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(got[0] >= 5 && got[1] >= 3, "{got:?}");
        assert!(a.status().llrq.is_some() && a.status().fs_state & 3 == 2);
        // stopping one slot leaves the other running
        b.stop();
        assert!(fake.slot_enabled(0) && !fake.slot_enabled(1));
        assert_eq!((a.llrq_cfg().unwrap() >> 8) & 0x3F, 2);
        drop(b);
        assert!(dev.is_open());
        drop(a);
        assert!(!dev.is_open() && !fake.enabled());
    }

    #[test]
    fn without_the_llr_queue_region() {
        let fake = FakeRxDevice::new(sig(1e6, 0.0, "qpsk1/2"));
        fake.set_llrq_region(None);
        let e = fake.device().open_slot(0).err().unwrap();
        assert!(e.contains("LLR queue region"), "{e}");
        // a 1.x core does not need it
        fake.set_version(0x0001_0401);
        fake.device().open_slot(0).unwrap();
    }

    #[test]
    fn stale_packets_after_a_restart_are_dropped() {
        let fake = FakeRxDevice::new(sig(1e6, 0.0, "qpsk1/2"));
        let dev = fake.device();
        let mut a = dev.open_slot(0).unwrap();
        a.start(&setup(1e6, 0.0, "qpsk1/2")).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        // frames of qpsk1/2 completed into the ring but not taken yet, then
        // the slot is restarted with qpsk3/4 (core 2.0: the ring is not
        // reset, the other slot may run): they are dropped
        a.start(&setup(1e6, 0.0, "qpsk3/4")).unwrap();
        let mut pkt = vec![0u8; PKT_BYTES];
        while a.poll_packet(&mut pkt).unwrap().is_some() {
            assert_eq!(PacketHeader::parse(&pkt).modcod, 7);
        }
        assert!(a.stale() >= 2, "{}", a.stale());
    }

    #[test]
    fn snapshots_take_turns() {
        let fake = FakeRxDevice::new(sig(1e6, -2e6, "qpsk1/2"));
        fake.add_signal(sig(500e3, 2e6, "qpsk1/2"));
        let dev = fake.device();
        let (mut a, mut b) = (dev.open_slot(0).unwrap(), dev.open_slot(1).unwrap());
        a.start(&setup(1e6, -2e6, "qpsk1/2")).unwrap();
        b.start(&setup(500e3, 2e6, "qpsk1/2")).unwrap();
        let mut out = Vec::new();
        let mut got = [0; 2];
        let t0 = Instant::now();
        while (got[0] < 2 || got[1] < 2) && t0.elapsed() < Duration::from_secs(5) {
            got[0] += a.snapshot(false, &mut out) as u32;
            got[1] += b.snapshot(false, &mut out) as u32;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got[0] >= 2 && got[1] >= 2, "{got:?}");
    }

    #[test]
    fn mer() {
        let pts: Vec<(i16, i16)> = (0..1024).map(|k| if k % 2 == 0 { (4096, -4096) } else { (-4000, 4200) }).collect();
        let m = qpsk_mer_db(&pts).unwrap();
        assert!(m > 25.0 && m < 40.0, "{m}");
        assert!(qpsk_mer_db(&[]).is_none());
    }
}
