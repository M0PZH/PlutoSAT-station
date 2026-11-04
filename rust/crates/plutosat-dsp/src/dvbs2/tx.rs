//! DVB-S2 TX core set-up, port of the computations in `dvbs2/sw/dvbs2_tx.c`.
//!
//! What the tool loads into the core (`dvbs2/rtl/dvbs2_tx_axi.sv`):
//!
//! | register | value |
//! |---|---|
//! | SPS | [`TxSetup::sps`] |
//! | GOLD_XA / GOLD_XB | [`TxSetup::gold_xa`], [`TxSetup::gold_xb`] |
//! | NCO_FINC | [`TxSetup::nco_finc`] |
//! | COEF_ADDR = 0, then COEF_DATA x sps*16 | [`TxSetup::coef_words`] in order |
//! | CTRL | [`TxSetup::ctrl`] (enable, DAC select, NCO bypass when offset = 0); [`TxSetup::tone_ctrl`] for the test tone |
//!
//! Order in the tool: DMAC_CONTROL = 0 (drop transfers a previous run left
//! queued), CTRL = RESET, the registers above, CTRL, then the DMA is
//! enabled; at exit DMAC_CONTROL = 0 and CTRL = 0.
//!
//! Each BBFRAME goes to the DMA as [`dma_frame`]: a 32-bit little-endian
//! header word ([`frame_header`]), the BBFRAME, zero padded to 8 bytes.

use super::{gold_init, llround_u32, rrc, ConfigError, GOLD_CODES};
use crate::modcod::Modcod;

/// Taps per polyphase phase of the interpolator.
pub const TPP: usize = 16;
/// Largest samples-per-symbol the core supports.
pub const MAX_SPS: usize = 64;
/// Coefficient width in the core (words are masked to 18 bits).
pub const COEF_BITS: u32 = 18;
/// Core ID register value ("DVS2").
pub const CORE_ID: u32 = 0x4456_5332;

/// CTRL bits.
pub const CTRL_ENABLE: u32 = 1 << 0;
pub const CTRL_RESET: u32 = 1 << 1;
pub const CTRL_DACSEL: u32 = 1 << 2;
pub const CTRL_NCOBYP: u32 = 1 << 3;
/// Carrier only: an unmodulated test tone at the NCO offset (dvbs2-tx
/// --tone; older bitstreams ignore the bit, read CTRL back to check).
pub const CTRL_CARRIER: u32 = 1 << 4;

/// Integer RRC interpolator coefficients, length `sps * 16`, index
/// `p + sps * j` for phase p, tap j (`rrc_coefs()` of dvbs2_tx.c, same as
/// `txmodel.rrc_coefs(sps, rolloff, 16)` up to the rounding rule: the C
/// tool rounds half away from zero). Scaled so a worst-case QPSK sequence
/// stays below 0.8 of full scale.
pub fn rrc_coefs(sps: usize, alpha: f64) -> Vec<i32> {
    assert!((1..=MAX_SPS).contains(&sps));
    let n = sps * TPP;
    let h: Vec<f64> = (0..n).map(|i| rrc((i as f64 - (n as f64 - 1.0) / 2.0) / sps as f64, alpha)).collect();
    let mut worst = 0.0f64;
    for p in 0..sps {
        let mut s = 0.0;
        for j in 0..TPP {
            s += h[p + sps * j].abs();
        }
        if s > worst {
            worst = s;
        }
    }
    let scale = 0.80 * 32767.0 * (1u32 << 17) as f64 / (worst * 23170.0);
    h.iter().map(|&v| (v * scale).round() as i32).collect()
}

/// The COEF_DATA words in load order: phase by phase, 16 taps each,
/// masked to 18 bits.
pub fn coef_words(coefs: &[i32], sps: usize) -> Vec<u32> {
    let mut w = Vec::with_capacity(sps * TPP);
    for p in 0..sps {
        for j in 0..TPP {
            w.push(coefs[p + sps * j] as u32 & 0x3FFFF);
        }
    }
    w
}

/// NCO_FINC for a digital frequency offset: `llround(offset / fs * 2^32)`.
pub fn nco_finc(offset_hz: f64, fs: f64) -> u32 {
    llround_u32(offset_hz / fs * 4294967296.0)
}

/// DMA frame header word: `0xB5000000 | pilots << 4 | rate index`.
pub fn frame_header(modcod: Modcod, pilots: bool) -> u32 {
    0xB500_0000 | ((pilots as u32) << 4) | modcod.index() as u32
}

/// One DMA transfer: header (little endian) + BBFRAME, padded with zeros
/// to a multiple of 8 bytes (64-bit DMA beats). `frame` must be Kbch/8
/// bytes.
pub fn dma_frame(modcod: Modcod, pilots: bool, frame: &[u8]) -> Vec<u8> {
    let len = (4 + frame.len() + 7) & !7;
    let mut buf = vec![0u8; len];
    buf[..4].copy_from_slice(&frame_header(modcod, pilots).to_le_bytes());
    buf[4..4 + frame.len()].copy_from_slice(frame);
    buf
}

/// Parameters of a transmission (the options of dvbs2-tx).
#[derive(Debug, Clone, PartialEq)]
pub struct TxParams {
    /// Symbol rate, S/s (default 500 kS/s).
    pub sym_rate: f64,
    /// AD9363 DAC sample rate (default 12 MS/s); must be an integer
    /// multiple 2..=64 of the symbol rate.
    pub fs: f64,
    pub modcod: Modcod,
    pub pilots: bool,
    /// 0.35, 0.25 or 0.20.
    pub rolloff: f64,
    /// PL scrambling Gold code, < 262143.
    pub gold: u32,
    /// Digital frequency offset (NCO), Hz.
    pub offset_hz: f64,
}

impl Default for TxParams {
    fn default() -> Self {
        TxParams {
            sym_rate: 500e3,
            fs: 12e6,
            modcod: Modcod::DEFAULT,
            pilots: false,
            rolloff: 0.35,
            gold: 0,
            offset_hz: 0.0,
        }
    }
}

/// Everything dvbs2-tx writes to the core.
#[derive(Debug, Clone, PartialEq)]
pub struct TxSetup {
    pub sps: u32,
    pub gold_xa: u32,
    pub gold_xb: u32,
    pub nco_finc: u32,
    /// Signed coefficients, index `p + sps * j`.
    pub coefs: Vec<i32>,
    /// COEF_DATA words in load order.
    pub coef_words: Vec<u32>,
    /// CTRL value to start the core.
    pub ctrl: u32,
    /// DMA frame header word for each BBFRAME.
    pub frame_header: u32,
}

impl TxSetup {
    /// CTRL for the carrier-only test tone (`--tone`); needs a non-zero
    /// offset.
    pub fn tone_ctrl(&self, params: &TxParams) -> Result<u32, ConfigError> {
        if params.offset_hz == 0.0 {
            return Err(ConfigError("--tone needs a non-zero --offset".into()));
        }
        Ok(self.ctrl | CTRL_CARRIER)
    }
}

impl TxParams {
    /// Samples per symbol, with the tool's validity check.
    pub fn sps(&self) -> Result<u32, ConfigError> {
        let sps = (self.fs / self.sym_rate).round() as i64;
        if sps < 2 || sps > MAX_SPS as i64 || (sps as f64 * self.sym_rate - self.fs).abs() > 0.5 {
            return Err(ConfigError(format!("fs/sym-rate must be an integer in 2..{MAX_SPS}")));
        }
        Ok(sps as u32)
    }

    /// Compute the register values (same checks as dvbs2-tx).
    pub fn setup(&self) -> Result<TxSetup, ConfigError> {
        let sps = self.sps()?;
        if self.gold >= GOLD_CODES {
            return Err(ConfigError("Gold code must be < 262143".into()));
        }
        let coefs = rrc_coefs(sps as usize, self.rolloff);
        let (xa, xb) = gold_init(self.gold);
        Ok(TxSetup {
            sps,
            gold_xa: xa,
            gold_xb: xb,
            nco_finc: nco_finc(self.offset_hz, self.fs),
            coef_words: coef_words(&coefs, sps as usize),
            coefs,
            ctrl: CTRL_ENABLE | CTRL_DACSEL | if self.offset_hz == 0.0 { CTRL_NCOBYP } else { 0 },
            frame_header: frame_header(self.modcod, self.pilots),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let s = TxParams::default().setup().unwrap();
        assert_eq!(s.sps, 24);
        assert_eq!(s.coefs.len(), 24 * 16);
        assert_eq!(s.ctrl, CTRL_ENABLE | CTRL_DACSEL | CTRL_NCOBYP);
        assert_eq!(s.frame_header, 0xB500_0003);
        assert!(s.coefs.iter().all(|&c| c.abs() < 1 << 17));
        // symmetric impulse response
        let n = s.coefs.len();
        for i in 0..n {
            assert_eq!(s.coefs[i], s.coefs[n - 1 - i]);
        }
    }

    #[test]
    fn bad_params() {
        let mut p = TxParams { sym_rate: 333e3, ..Default::default() };
        assert!(p.setup().is_err());
        p.sym_rate = 500e3;
        p.gold = GOLD_CODES;
        assert!(p.setup().is_err());
    }

    #[test]
    fn finc_negative() {
        assert_eq!(nco_finc(-3e6, 12e6), 0xC000_0000);
        assert_eq!(nco_finc(1.0, 4294967296.0), 1);
    }

    #[test]
    fn dma() {
        let m = Modcod::DEFAULT;
        let f = vec![0x5Au8; m.kbch_bytes()];
        let d = dma_frame(m, true, &f);
        assert_eq!(d.len() % 8, 0);
        assert_eq!(&d[..4], &[0x13, 0, 0, 0xB5]);
        assert_eq!(d[4], 0x5A);
    }
}
