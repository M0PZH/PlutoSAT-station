//! Register-level driver of the PL DVB-S2 transmitter (`dvbs2_tx_axi`): the
//! sequence of `plutosat tx` (plutosat-cli `tx.rs`), generic over [`RegIo`]
//! so it runs on the UIO maps and on the simulated core ([`super::fake`]).

use plutosat_dsp::dvbs2::tx::TxSetup;
use plutosat_hw::{AxiDmac, CoreDev, DmaBuf, RegIo, RegIoExt, TxRing, Uio, UioMap};
use plutosat_regs::dvbs2_tx as reg;

/// DMA ring: slots of 8 kB (the largest DMA frame is 4 + 7274 bytes).
pub const SLOT_BYTES: usize = 8192;
pub const NSLOTS: usize = 16;

/// The core's counters and levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxRegs {
    pub version: u32,
    pub ctrl: u32,
    pub data_frames: u32,
    pub dummy_frames: u32,
    pub len_errors: u32,
    pub hdr_errors: u32,
    pub fifo_level: u32,
    pub dac_underrun: u32,
    pub fifo_frames: u32,
}

/// What the TX slot needs from a transmitter core.
pub trait TxHw: Send {
    /// Load the set-up and start the core (soft reset: counters from 0):
    /// framing (dummy PLFRAMEs until BBFRAMEs come) with the DMA enabled,
    /// or the carrier-only tone (no DMA).
    fn start(&mut self, s: &TxSetup, fs: f64, carrier_only: bool) -> Result<(), String>;
    /// Queue one DMA frame (header + BBFRAME, a multiple of 8 bytes);
    /// false when the DMA queue is full (nothing done).
    fn send(&mut self, pkt: &[u8]) -> Result<bool, String>;
    /// A new NCO step and CTRL (frequency change on air).
    fn set_nco(&mut self, finc: u32, ctrl: u32);
    fn status(&self) -> TxRegs;
    /// Stop framing, give DAC channel 0 back, drop queued DMA transfers.
    fn stop(&mut self);
}

/// The driver: core registers `R`, axi_dmac `D`, DMA buffer `B`.
pub struct PlTx<R: RegIo, D: RegIo, B: RegIo> {
    regs: R,
    ring: TxRing<D, B>,
    _uio: Option<Uio>,
    running: bool,
}

pub type BoardTx = PlTx<UioMap, UioMap, UioMap>;

impl BoardTx {
    /// Open and lock the `dvbs2-tx` UIO device.
    pub fn open() -> Result<BoardTx, String> {
        let dev = CoreDev::open(&reg::CORE).map_err(|e| e.to_string())?;
        let dmac = dev.map("dmac").map_err(|e| e.to_string())?;
        let buf = dev.map("buffer").map_err(|e| e.to_string())?;
        let phys = buf.phys();
        let CoreDev { uio, regs, .. } = dev;
        PlTx::new(regs, dmac, buf, phys, Some(uio))
    }
}

/// The board's transmitter core VERSION, read without taking the lock
/// (None: no `dvbs2-tx` device or no core answering).
pub fn probe_board_version() -> Option<u32> {
    let root = plutosat_hw::SysRoot::default();
    let uio = Uio::open_in(&root, reg::CORE.uio, plutosat_hw::LockMode::None).ok()?;
    let regs = uio.map(0).ok()?;
    (regs.read32(reg::CORE.id_offset) == reg::CORE.id_value).then(|| regs.read32(reg::CORE.version_offset))
}

impl<R: RegIo, D: RegIo, B: RegIo> PlTx<R, D, B> {
    pub fn new(regs: R, dmac: D, buf: B, buf_phys: u64, uio: Option<Uio>) -> Result<Self, String> {
        if buf.size() < NSLOTS * SLOT_BYTES {
            return Err(format!("DMA buffer too small ({} bytes)", buf.size()));
        }
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("dvbs2-tx core not found (ID {id:08x})"));
        }
        let ring = TxRing::new(AxiDmac::new(dmac), DmaBuf::new(buf, buf_phys), SLOT_BYTES, NSLOTS).map_err(|e| e.to_string())?;
        Ok(PlTx { regs, ring, _uio: uio, running: false })
    }
}

impl<R: RegIo + Send, D: RegIo + Send, B: RegIo + Send> TxHw for PlTx<R, D, B> {
    fn start(&mut self, s: &TxSetup, fs: f64, carrier_only: bool) -> Result<(), String> {
        let version = self.regs.read32(reg::CORE.version_offset);
        s.check_version(version, fs).map_err(|e| e.0)?;
        // a previous run may have left transfers queued in the DMA: stop it
        // before the core reset, or their data reaches the fresh core
        self.ring.dmac.stop();
        let d = &self.regs;
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        std::thread::sleep(std::time::Duration::from_micros(10));
        d.wr(reg::SPS, reg::sps::SPS.val(s.rrc_p));
        if TxSetup::has_cic_register(version) {
            d.wr(reg::CIC, s.cic_word);
        }
        d.wr(reg::GOLD_XA, s.gold_xa);
        d.wr(reg::GOLD_XB, s.gold_xb);
        d.wr(reg::NCO_FINC, s.nco_finc);
        d.wr(reg::COEF_ADDR, 0);
        for w in &s.coef_words {
            d.wr(reg::COEF_DATA, reg::coef_data::DATA.val(*w));
        }
        if carrier_only {
            d.wr(reg::CTRL, s.ctrl | reg::ctrl::CARRIER_ONLY.val(1));
            if d.rd(reg::CTRL) & reg::ctrl::CARRIER_ONLY.mask() == 0 {
                d.wr(reg::CTRL, 0);
                return Err("this bitstream has no carrier-only mode".into());
            }
        } else {
            d.wr(reg::CTRL, s.ctrl);
            self.ring.start();
        }
        self.running = true;
        Ok(())
    }

    fn send(&mut self, pkt: &[u8]) -> Result<bool, String> {
        if !self.running || self.ring.dmac.queue_full() {
            return Ok(false);
        }
        self.ring.send(pkt, || false).map_err(|e| e.to_string())
    }

    fn set_nco(&mut self, finc: u32, ctrl: u32) {
        self.regs.wr(reg::NCO_FINC, finc);
        let carrier = self.regs.rd(reg::CTRL) & reg::ctrl::CARRIER_ONLY.mask();
        self.regs.wr(reg::CTRL, ctrl | carrier);
    }

    fn status(&self) -> TxRegs {
        let d = &self.regs;
        TxRegs {
            version: d.read32(reg::CORE.version_offset),
            ctrl: d.rd(reg::CTRL),
            data_frames: d.rd(reg::DATA_FRAMES),
            dummy_frames: d.rd(reg::DUMMY_FRAMES),
            len_errors: d.rd(reg::LEN_ERRORS),
            hdr_errors: d.rd(reg::HDR_ERRORS),
            fifo_level: d.rd(reg::FIFO_LEVEL),
            dac_underrun: d.rd(reg::DAC_UNDERRUN),
            fifo_frames: d.rd(reg::FIFO_FRAMES),
        }
    }

    fn stop(&mut self) {
        self.regs.wr(reg::CTRL, 0);
        self.ring.dmac.stop();
        self.running = false;
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> Drop for PlTx<R, D, B> {
    fn drop(&mut self) {
        // leave the core idle
        self.regs.write32(reg::CTRL.offset, 0);
        self.ring.dmac.stop();
    }
}
