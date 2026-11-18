//! DVB-S2 TX core set-up, port of the computations in `dvbs2/sw/dvbs2_tx.c`.
//!
//! What the tool loads into the core (`dvbs2/rtl/dvbs2_tx_axi.sv`):
//!
//! | register | value |
//! |---|---|
//! | SPS | [`TxSetup::rrc_p`] (the RRC interpolation P) |
//! | CIC (core >= 1.1) | [`TxSetup::cic_word`]: R (0 = off) and the output shift |
//! | GOLD_XA / GOLD_XB | [`TxSetup::gold_xa`], [`TxSetup::gold_xb`] |
//! | NCO_FINC | [`TxSetup::nco_finc`] |
//! | COEF_ADDR = 0, then COEF_DATA x P*16 | [`TxSetup::coef_words`] in order |
//! | CTRL | [`TxSetup::ctrl`] (enable, DAC select, NCO bypass when offset = 0); [`TxSetup::tone_ctrl`] for the test tone |
//!
//! Order in the tool: DMAC_CONTROL = 0 (drop transfers a previous run left
//! queued), CTRL = RESET, SPS, CIC (only on a core with VERSION >=
//! [`VERSION_CIC`]), the other registers above, CTRL, then the DMA is
//! enabled; at exit DMAC_CONTROL = 0 and CTRL = 0.
//!
//! Samples per symbol `sps = fs / sym_rate` (to 100 ppm) are split into the
//! RRC interpolation P <= 64 and a 3-stage CIC interpolation R = 2..32
//! behind it ([`tx_split`]): down to 33.33 kS/s (360 = 60 x 6) at 12 MS/s.
//!
//! Each BBFRAME goes to the DMA as [`dma_frame`]: a 32-bit little-endian
//! header word ([`frame_header`]), the BBFRAME, zero padded to 8 bytes.

use super::{gold_init, llround_u32, rrc, ConfigError, GOLD_CODES};
use crate::modcod::Modcod;

/// Taps per polyphase phase of the interpolator.
pub const TPP: usize = 16;
/// Largest RRC interpolation factor P (SPS register).
pub const MAX_SPS: usize = 64;
/// CIC stages.
pub const CIC_N: u32 = 3;
/// Largest CIC interpolation factor R.
pub const CIC_RMAX: u32 = 32;
/// First core version with the CIC register (1.1).
pub const VERSION_CIC: u32 = 0x0001_0001;
/// First core version with 8PSK and short FECFRAMEs (1.2: frame header
/// bits PSK8 / SHORT).
pub const VERSION_8PSK: u32 = 0x0001_0002;
/// Frame header bits (dvbs2_bb_adapter.sv): short FECFRAME, 8PSK (core >=
/// [`VERSION_8PSK`]).
pub const HDR_SHORT: u32 = 1 << 5;
pub const HDR_PSK8: u32 = 1 << 6;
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

/// CIC output shift `floor(log2 R^2)` (0 for R < 2): the CIC gain after
/// the shift, R^2 / 2^shift, is in [1, 2) (`cic_shift_for()` of dvbs2_tx.c
/// and txmodel.py).
pub fn cic_shift_for(r: u32) -> u32 {
    if r < 2 {
        return 0;
    }
    31 - (r * r).leading_zeros()
}

/// (P, R) for `sps` samples per symbol (`tx_split()` of dvbs2_tx.c and
/// txmodel.py): the RRC alone (R = 1) up to [`MAX_SPS`], else the largest
/// P <= 64 with R = sps / P an integer in 2..32 (the largest P keeps the
/// CIC images and droop smallest). None if not supported.
pub fn tx_split(sps: u32) -> Option<(u32, u32)> {
    if (2..=MAX_SPS as u32).contains(&sps) {
        return Some((sps, 1));
    }
    (2..=MAX_SPS as u32).rev().find(|&p| sps.is_multiple_of(p) && (2..=CIC_RMAX).contains(&(sps / p))).map(|p| (p, sps / p))
}

/// Integer RRC interpolator coefficients for interpolation by `p` with a
/// CIC by `r` behind it (r <= 1: none), length `p * 16`, index `p' + p * j`
/// for phase p', tap j (`rrc_coefs()` of dvbs2_tx.c, same as
/// `txmodel.rrc_coefs(p, rolloff, 16, cic_r=r)` up to the rounding rule:
/// the C tool rounds half away from zero). Scaled so a worst-case QPSK
/// sequence stays below 0.8 of full scale. With r >= 2 the taps also
/// pre-compensate the CIC droop (`h0 + a (2 h0 - h(-1) - h(+1))`,
/// a = 3 (1 - 1/r^2) / 24) and include 2^shift / r^2, the inverse of the
/// CIC gain, so the level is the same at every rate.
pub fn rrc_coefs(p: usize, r: u32, alpha: f64) -> Vec<i32> {
    assert!((1..=MAX_SPS).contains(&p));
    let n = p * TPP;
    let c = (n as f64 - 1.0) / 2.0;
    let (h, k): (Vec<f64>, f64) = if r >= 2 {
        let rr = r as f64 * r as f64;
        let a = CIC_N as f64 * (1.0 - 1.0 / rr) / 24.0;
        let h = (0..n as i64)
            .map(|i| {
                let hm = rrc(((i - 1) as f64 - c) / p as f64, alpha);
                let h0 = rrc((i as f64 - c) / p as f64, alpha);
                let hp = rrc(((i + 1) as f64 - c) / p as f64, alpha);
                h0 + a * (2.0 * h0 - hm - hp)
            })
            .collect();
        (h, (1u32 << cic_shift_for(r)) as f64 / rr)
    } else {
        ((0..n).map(|i| rrc((i as f64 - c) / p as f64, alpha)).collect(), 1.0)
    };
    let mut worst = 0.0f64;
    for q in 0..p {
        let mut s = 0.0;
        for j in 0..TPP {
            s += h[q + p * j].abs();
        }
        if s > worst {
            worst = s;
        }
    }
    let scale = 0.80 * 32767.0 * (1u32 << 17) as f64 / (worst * 23170.0) * k;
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

/// DMA frame header word: `0xB5000000 | psk8 << 6 | short << 5 | pilots
/// << 4 | rate index`.
pub fn frame_header(modcod: Modcod, pilots: bool) -> u32 {
    0xB500_0000
        | if modcod.psk8() { HDR_PSK8 } else { 0 }
        | if modcod.short() { HDR_SHORT } else { 0 }
        | ((pilots as u32) << 4)
        | modcod.rate_index() as u32
}

/// Whether a core of this VERSION transmits the code: QPSK normal frames
/// always, 8PSK and short frames from [`VERSION_8PSK`].
pub fn core_transmits(version: u32, m: Modcod) -> bool {
    m.basic() || version >= VERSION_8PSK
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
    /// AD9363 DAC sample rate (default 12 MS/s); fs / sym_rate must be an
    /// integer (to 100 ppm) that [`tx_split`] supports.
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
    /// Samples per symbol at the DAC, P x R.
    pub sps: u32,
    /// The RRC interpolation P (SPS register).
    pub rrc_p: u32,
    /// The CIC interpolation R (1: no CIC).
    pub cic_r: u32,
    /// The CIC output shift.
    pub cic_shift: u32,
    /// The CIC register word: R (0 when off) | shift << 8.
    pub cic_word: u32,
    /// The exact symbol rate fs / sps.
    pub sym_rate: f64,
    pub gold_xa: u32,
    pub gold_xb: u32,
    pub nco_finc: u32,
    /// Signed coefficients, index `p + rrc_p * j`.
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

    /// Whether a core of this VERSION has the CIC register.
    pub fn has_cic_register(version: u32) -> bool {
        version >= VERSION_CIC
    }

    /// The code needs a core with 8PSK and short FECFRAMEs ([`VERSION_8PSK`]).
    pub fn needs_8psk(&self) -> bool {
        self.frame_header & (HDR_PSK8 | HDR_SHORT) != 0
    }

    /// Refuse a set-up that needs 8PSK / short frames or the CIC on a core
    /// without them (the messages of dvbs2-tx).
    pub fn check_version(&self, version: u32, fs: f64) -> Result<(), ConfigError> {
        if self.needs_8psk() && version < VERSION_8PSK {
            return Err(ConfigError(format!(
                "core version {}.{} has no 8PSK or short FECFRAMEs",
                version >> 16,
                version & 0xFFFF
            )));
        }
        if self.cic_r >= 2 && !Self::has_cic_register(version) {
            return Err(ConfigError(format!(
                "core version {}.{} has no CIC: at most {MAX_SPS} samples per symbol (symbol rate >= {:.0} S/s)",
                version >> 16,
                version & 0xFFFF,
                fs / MAX_SPS as f64
            )));
        }
        Ok(())
    }

    /// What `dvbs2-tx --dump-coefs` prints: `P R CIC_SHIFT`, the P x 16
    /// taps in COEF_DATA order, `GOLD_XA GOLD_XB`, NCO_FINC.
    pub fn dump_coefs(&self) -> String {
        let p = self.rrc_p as usize;
        let mut s = format!("{} {} {}\n", self.rrc_p, self.cic_r, self.cic_shift);
        let mut taps = Vec::with_capacity(p * TPP);
        for q in 0..p {
            for j in 0..TPP {
                taps.push(self.coefs[q + p * j].to_string());
            }
        }
        s += &taps.join(" ");
        s += &format!("\n{} {}\n{}\n", self.gold_xa, self.gold_xb, self.nco_finc);
        s
    }
}

impl TxParams {
    /// Samples per symbol and (P, R), with the tool's validity check: fs /
    /// sym_rate within 100 ppm (at least 0.5 Hz) of an integer that
    /// [`tx_split`] supports (so 33333 means 12e6 / 360).
    pub fn split(&self) -> Result<(u32, u32, u32), ConfigError> {
        let sps = (self.fs / self.sym_rate).round() as i64;
        let tol = (1e-4 * self.fs).max(0.5);
        let sp = if sps >= 2 && (sps as f64 * self.sym_rate - self.fs).abs() <= tol { tx_split(sps as u32) } else { None };
        match sp {
            Some((p, r)) => Ok((sps as u32, p, r)),
            None => Err(ConfigError(format!(
                "fs/sym-rate must be an integer in 2..{MAX_SPS}, or P x R with P <= {MAX_SPS} and R in 2..{CIC_RMAX}"
            ))),
        }
    }

    /// Samples per symbol (see [`split`](Self::split)).
    pub fn sps(&self) -> Result<u32, ConfigError> {
        self.split().map(|s| s.0)
    }

    /// The symbol rate the core runs at: fs / sps.
    pub fn exact_sym_rate(&self) -> Result<f64, ConfigError> {
        Ok(self.fs / self.sps()? as f64)
    }

    /// Compute the register values (same checks as dvbs2-tx).
    pub fn setup(&self) -> Result<TxSetup, ConfigError> {
        let (sps, p, r) = self.split()?;
        if self.gold >= GOLD_CODES {
            return Err(ConfigError("Gold code must be < 262143".into()));
        }
        let coefs = rrc_coefs(p as usize, r, self.rolloff);
        let (xa, xb) = gold_init(self.gold);
        let shift = cic_shift_for(r);
        Ok(TxSetup {
            sps,
            rrc_p: p,
            cic_r: r,
            cic_shift: shift,
            cic_word: if r >= 2 { r } else { 0 } | shift << 8,
            sym_rate: self.fs / sps as f64,
            gold_xa: xa,
            gold_xb: xb,
            nco_finc: nco_finc(self.offset_hz, self.fs),
            coef_words: coef_words(&coefs, p as usize),
            coefs,
            ctrl: CTRL_ENABLE | CTRL_DACSEL | if self.offset_hz == 0.0 { CTRL_NCOBYP } else { 0 },
            frame_header: frame_header(self.modcod, self.pilots),
        })
    }
}

/// The supported samples per symbol nearest to `fs / sym_rate` within
/// `tol` (relative) of the requested rate, searching outwards from the
/// nearest integer (the daemon's rule for the standard QO-100 rates:
/// 333000 -> 36 = 333333 S/s, 66000 -> 182, 33000 -> 364 at 12 MS/s).
pub fn snap_sps(sym_rate: f64, fs: f64, tol: f64) -> Option<u32> {
    if !(sym_rate > 0.0 && fs > 0.0) {
        return None;
    }
    let x = fs / sym_rate;
    let mut c: Vec<u32> = Vec::new();
    let n = x.round().max(2.0) as i64;
    for d in 0..64i64 {
        for s in [n - d, n + d] {
            if s >= 2 && !c.contains(&(s as u32)) {
                c.push(s as u32);
            }
        }
    }
    c.sort_by(|a, b| (*a as f64 - x).abs().total_cmp(&(*b as f64 - x).abs()));
    c.into_iter().find(|&s| tx_split(s).is_some() && ((fs / s as f64 - sym_rate) / sym_rate).abs() <= tol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let s = TxParams::default().setup().unwrap();
        assert_eq!(s.sps, 24);
        assert_eq!((s.rrc_p, s.cic_r, s.cic_shift, s.cic_word), (24, 1, 0, 0));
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
        let mut p = TxParams { sym_rate: 337e3, ..Default::default() };
        assert!(p.setup().is_err());
        p.sym_rate = 12e6 / 67.0; // 67 is prime: no P x R
        assert!(p.setup().is_err());
        p.sym_rate = 500e3;
        p.gold = GOLD_CODES;
        assert!(p.setup().is_err());
    }

    #[test]
    fn cic_split_and_rates() {
        assert_eq!(cic_shift_for(1), 0);
        assert_eq!(cic_shift_for(2), 2);
        assert_eq!(cic_shift_for(3), 3);
        assert_eq!(cic_shift_for(6), 5);
        assert_eq!(cic_shift_for(32), 10);
        assert_eq!(tx_split(64), Some((64, 1)));
        assert_eq!(tx_split(360), Some((60, 6)));
        assert_eq!(tx_split(96), Some((48, 2)));
        assert_eq!(tx_split(182), Some((26, 7)));
        assert_eq!(tx_split(364), Some((52, 7)));
        assert_eq!(tx_split(67), None);
        assert_eq!(tx_split(2048), Some((64, 32)));
        assert_eq!(tx_split(2049), None);
        // 33333 S/s: 12e6 / 360 to 100 ppm; the exact rate
        let p = TxParams { sym_rate: 33333.0, ..Default::default() };
        let s = p.setup().unwrap();
        assert_eq!((s.sps, s.rrc_p, s.cic_r, s.cic_shift, s.cic_word), (360, 60, 6, 5, 6 | 5 << 8));
        assert!((s.sym_rate - 12e6 / 360.0).abs() < 1e-9);
        assert_eq!(s.coefs.len(), 60 * 16);
        assert!(s.check_version(0x0001_0000, 12e6).is_err());
        assert!(s.check_version(VERSION_CIC, 12e6).is_ok());
        // the standard QO-100 rates of the front end's list
        for (sr, sps) in [(33000.0, 364), (66000.0, 182), (125e3, 96), (250e3, 48), (333000.0, 36), (500e3, 24), (1e6, 12), (1.5e6, 8), (2e6, 6)] {
            assert_eq!(snap_sps(sr, 12e6, 0.005), Some(sps), "{sr}");
        }
        assert_eq!(snap_sps(12e6 / 67.0, 12e6, 0.02), Some(66), "67 unsupported: the next nearest");
        assert_eq!(snap_sps(12e6 / 67.0, 12e6, 0.001), None);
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
        // dvbs2_tx.c: {psk8, short, pilots, rate_idx}
        let h = |s: &str, p: bool| frame_header(s.parse().unwrap(), p);
        assert_eq!(h("8psk3/5", false), 0xB500_0044);
        assert_eq!(h("8psk9/10", true), 0xB500_005A);
        assert_eq!(h("qpsk1/4 short", false), 0xB500_0020);
        assert_eq!(h("8psk8/9 short", true), 0xB500_0079);
        let p = TxParams { modcod: "8psk2/3".parse().unwrap(), ..Default::default() };
        let s = p.setup().unwrap();
        assert!(s.needs_8psk());
        assert_eq!(s.check_version(VERSION_CIC, 12e6).unwrap_err().0, "core version 1.1 has no 8PSK or short FECFRAMEs");
        assert!(s.check_version(VERSION_8PSK, 12e6).is_ok());
        assert!(!TxParams::default().setup().unwrap().needs_8psk());
        assert!(core_transmits(VERSION_CIC, Modcod::DEFAULT) && !core_transmits(VERSION_CIC, p.modcod));
    }
}
