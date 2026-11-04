//! Register-level driver of the PL DVB-S2 receiver (`dvbs2_rx_axi`): the
//! sequence of `plutosat rx` (plutosat-cli `rx.rs`), generic over
//! [`RegIo`] so it runs on the UIO maps and on the simulated core
//! ([`super::fake`]) alike.

use plutosat_dsp::dvbs2::rx::{snap_point, PacketHeader, PlsRegs, RxSetup, StatusRegs};
use plutosat_hw::{AxiDmac, CoreDev, DmaBuf, RegIo, RegIoExt, RxRing, Uio, UioMap};
use plutosat_regs::dvbs2_rx as reg;

pub const NSLOTS: usize = 64;
pub const PKT_BYTES: usize = reg::PKT_BYTES as usize;

/// What the slot thread needs from a receiver core.
pub trait RxHw: Send {
    /// Load the configuration, start the DMA and the core (soft reset:
    /// the core's counters restart from 0).
    fn start(&mut self, s: &RxSetup) -> Result<(), String>;
    /// Disable the core and the DMA.
    fn stop(&mut self);
    fn status(&self) -> StatusRegs;
    /// The core's VERSION register.
    fn version(&self) -> u32;
    /// PLS_DATA (the last confident decode of a data header) on a core
    /// with the PLS decoder (>= 1.2), else None. One register read: cheap
    /// enough for every poll.
    fn pls_data(&self) -> Option<u32>;
    /// Copy the oldest completed DMA packet into `out` (header + BBFRAME,
    /// [`PacketHeader::copy_bytes`] long) and release its slot.
    fn poll_packet(&mut self, out: &mut [u8]) -> Result<Option<usize>, String>;
    /// If a constellation capture is complete: read it into `out`; then arm
    /// a new one. Returns whether `out` was filled.
    fn snapshot(&mut self, raw: bool, out: &mut Vec<(i16, i16)>) -> bool;
}

/// The driver: core registers `R`, axi_dmac `D`, DMA buffer `B`.
pub struct PlRx<R: RegIo, D: RegIo, B: RegIo> {
    regs: R,
    ring: RxRing<D, B>,
    /// Keeps the core's UIO device (and its flock) open.
    _uio: Option<Uio>,
    running: bool,
    version: u32,
}

pub type BoardRx = PlRx<UioMap, UioMap, UioMap>;

impl BoardRx {
    /// Open and lock the `dvbs2-rx` UIO device.
    pub fn open() -> Result<BoardRx, String> {
        let dev = CoreDev::open(&reg::CORE).map_err(|e| e.to_string())?;
        let dmac = dev.map("dmac").map_err(|e| e.to_string())?;
        let buf = dev.map("buffer").map_err(|e| e.to_string())?;
        let phys = buf.phys();
        let CoreDev { uio, regs, .. } = dev;
        PlRx::new(regs, dmac, buf, phys, Some(uio))
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> PlRx<R, D, B> {
    pub fn new(regs: R, dmac: D, buf: B, buf_phys: u64, uio: Option<Uio>) -> Result<Self, String> {
        if buf.size() < NSLOTS * PKT_BYTES {
            return Err(format!("DMA buffer too small ({} bytes)", buf.size()));
        }
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("dvbs2-rx core not found (ID {id:08x})"));
        }
        let ring = RxRing::new(AxiDmac::new(dmac), DmaBuf::new(buf, buf_phys), PKT_BYTES, NSLOTS).map_err(|e| e.to_string())?;
        let version = regs.read32(reg::CORE.version_offset);
        Ok(PlRx { regs, ring, _uio: uio, running: false, version })
    }

    fn sleep_us(us: u64) {
        std::thread::sleep(std::time::Duration::from_micros(us));
    }
}

impl<R: RegIo + Send, D: RegIo + Send, B: RegIo + Send> RxHw for PlRx<R, D, B> {
    fn start(&mut self, s: &RxSetup) -> Result<(), String> {
        let d = &self.regs;
        let version = d.read32(reg::CORE.version_offset);
        self.version = version;
        s.check_version(version).map_err(|e| e.0)?;
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        Self::sleep_us(10);
        d.wr(reg::MODCOD, s.modcod_reg);
        d.wr(reg::GOLD_XA, s.gold_xa);
        d.wr(reg::GOLD_XB, s.gold_xb);
        d.wr(reg::DDC_FINC, s.ddc_finc);
        d.wr(reg::DDC_CFG, s.ddc_cfg);
        // DDC_CFG: FIR decimation D | taps << 8 | shift << 24; the CIC
        // (total decimation R x D) exists from core 1.1 on
        if RxSetup::has_cic_register(version) {
            d.wr(reg::DDC_CIC, s.ddc_cic);
        }
        d.wr(reg::DDC_COEF_ADDR, 0);
        for w in &s.ddc_words {
            d.wr(reg::DDC_COEF_DATA, reg::ddc_coef_data::DATA.val(*w));
        }
        d.wr(reg::RRC_COEF_ADDR, 0);
        for w in &s.rrc_words {
            d.wr(reg::RRC_COEF_DATA, reg::rrc_coef_data::DATA.val(*w));
        }
        d.wr(reg::TIMING_GAINS, s.timing_gains);
        d.wr(reg::FS_THRESH, s.fs_thresh);
        d.wr(reg::PLL_KP, s.pll_kp);
        d.wr(reg::PLL_KI, s.pll_ki);
        d.wr(reg::LDPC_MAX_IT, s.ldpc_max_it);
        // the timing integrator's start value (core 1.2): taken at the soft reset below
        if RxSetup::has_timing_integ(version) {
            d.write32(reg::TIMING_INTEG.offset, s.timing_integ0 as u32);
        }
        // the PLS decoder's frequency grid (core 1.2), if not the default
        if let (Some(v), true) = (s.pls_cfg, RxSetup::has_pls(version)) {
            d.wr(reg::PLS_CFG, v);
        }
        // DMA: reset the controller, queue transfers
        self.ring.start().map_err(|e| e.to_string())?;
        // soft reset again so the core starts with the new configuration
        let d = &self.regs;
        d.wr(reg::CTRL, reg::ctrl::RESET.val(1));
        Self::sleep_us(10);
        d.wr(reg::CTRL, reg::ctrl::ENABLE.val(1));
        // arm the first constellation capture
        d.wr(reg::SNAP_CTRL, reg::snap_ctrl::ARM.val(1));
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) {
        self.regs.wr(reg::CTRL, 0);
        self.ring.dmac.stop();
        self.running = false;
    }

    fn status(&self) -> StatusRegs {
        let d = &self.regs;
        StatusRegs {
            fs_state: d.rd(reg::FS_STATE),
            fs_found: d.rd(reg::FS_FOUND),
            fs_flywheel: d.rd(reg::FS_FLYWHEEL),
            fs_lost: d.rd(reg::FS_LOST),
            freq: d.rd(reg::FREQ),
            amp: d.rd(reg::AMP),
            energy: d.rd(reg::ENERGY),
            agc_gain: d.rd(reg::AGC_GAIN),
            frames: d.rd(reg::FRAMES),
            ldpc_frames: d.rd(reg::LDPC_FRAMES),
            ldpc_failed: d.rd(reg::LDPC_FAILED),
            pkt_dropped: d.rd(reg::PKT_DROPPED),
            carrier_acq: d.rd(reg::CARRIER_ACQ),
            carrier_retype: d.rd(reg::CARRIER_RETYPE),
            bch: d.rd(reg::BCH),
            raw_err: d.rd(reg::RAW_ERR),
            raw_bits: d.rd(reg::RAW_BITS),
            bch_biterr: d.rd(reg::BCH_BITERR),
            in_ovf: d.rd(reg::IN_OVERFLOWS),
            ddc_dropped: d.rd(reg::DDC_DROPPED),
            pls: RxSetup::has_pls(self.version).then(|| PlsRegs {
                last: d.rd(reg::PLS_LAST),
                data: d.rd(reg::PLS_DATA),
                freq: d.rd(reg::PLS_FREQ),
                best: d.rd(reg::PLS_BEST),
                second: d.rd(reg::PLS_SECOND),
                diff: d.rd(reg::PLS_DIFF),
                seen: d.rd(reg::PLS_SEEN),
                skipped: d.rd(reg::PLS_SKIPPED),
            }),
        }
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn pls_data(&self) -> Option<u32> {
        RxSetup::has_pls(self.version).then(|| self.regs.rd(reg::PLS_DATA))
    }

    fn poll_packet(&mut self, out: &mut [u8]) -> Result<Option<usize>, String> {
        if !self.running {
            return Ok(None);
        }
        self.ring.fill().map_err(|e| e.to_string())?;
        let Some(off) = self.ring.poll() else { return Ok(None) };
        // uncached device memory: copy out with aligned words, work on the copy
        let h = PacketHeader::from_u64(self.ring.buf.read_u64(off));
        let n = h.copy_bytes().min(out.len());
        self.ring.buf.copy_out(off, &mut out[..n]);
        self.ring.release().map_err(|e| e.to_string())?;
        Ok(Some(n))
    }

    fn snapshot(&mut self, raw: bool, out: &mut Vec<(i16, i16)>) -> bool {
        let d = &self.regs;
        let st = d.rd(reg::SNAP_CTRL);
        let (busy, done) = (reg::snap_ctrl::BUSY.get(st), reg::snap_ctrl::DONE.get(st));
        let mut got = false;
        if busy == 0 && done == 1 {
            d.wr(reg::SNAP_ADDR, 0);
            out.clear();
            for _ in 0..reg::SNAP_SYMBOLS {
                out.push(snap_point(d.rd(reg::SNAP_DATA)));
            }
            got = true;
        }
        if busy == 0 {
            d.wr(reg::SNAP_CTRL, reg::snap_ctrl::ARM.val(1) | reg::snap_ctrl::SOURCE.val(raw as u32));
        }
        got
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> Drop for PlRx<R, D, B> {
    fn drop(&mut self) {
        // leave the core idle
        self.regs.write32(reg::CTRL.offset, 0);
        self.ring.dmac.stop();
    }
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
    fn timing_integrator_written_on_core_1_2() {
        use crate::rx::fake::{FakeRxDevice, FakeSignal, TsSource};
        let fake = FakeRxDevice::new(FakeSignal {
            modcod: plutosat_dsp::modcod::Modcod::DEFAULT,
            pilots: false,
            sym_rate: 333000.0,
            gold: 0,
            offset_hz: 0.0,
            esn0_db: 9.0,
            adc_rate: 12e6,
            ts: TsSource::Null,
        });
        let c = crate::config::RxConfig { sym_rate: 333000.0, ..Default::default() };
        let s = c.rx_params(12e6, plutosat_dsp::modcod::Modcod::DEFAULT, false).setup().unwrap();
        assert_eq!(s.timing_integ0, 33588);
        let mut hw = fake.open().unwrap();
        hw.start(&s).unwrap();
        let w = fake.regs().writes();
        assert_eq!(reg::CORE.version_value >= 0x0001_0200, w.contains(&(reg::TIMING_INTEG.offset, 33588)));
        let i = w.iter().position(|x| x.0 == reg::TIMING_INTEG.offset);
        let last_reset = w.iter().rposition(|x| x.0 == reg::CTRL.offset && x.1 == reg::ctrl::RESET.val(1));
        assert!(i.is_none() || i < last_reset, "before the soft reset");
    }

    #[test]
    fn mer() {
        let pts: Vec<(i16, i16)> = (0..1024).map(|k| if k % 2 == 0 { (4096, -4096) } else { (-4000, 4200) }).collect();
        let m = qpsk_mer_db(&pts).unwrap();
        assert!(m > 25.0 && m < 40.0, "{m}");
        assert!(qpsk_mer_db(&[]).is_none());
    }
}
