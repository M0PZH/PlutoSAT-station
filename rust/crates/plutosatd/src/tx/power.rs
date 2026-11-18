//! The transmitter's output level (api.md 7.8): the core's digital level
//! (dBFS, from the RRC taps the core is loaded with), the AD9363
//! attenuation, and, only with a calibration (`[tx.power_cal]`), an
//! estimate in dBm. Without one nothing pretends to be dBm.

use crate::config::TxConfig;
use crate::util::round;
use plutosat_dsp::dvbs2::tx::{cic_shift_for, TxSetup, TPP};
use serde_json::{json, Value};

/// The core's symbol amplitude per axis (`SYM_A` of dvbs2_tx.sv: 1/sqrt(2)
/// in Q1.15).
const SYM_A: f64 = 23170.0;
/// The RRC accumulator shift (`ACC_SHIFT` of dvbs2_rrc_interp.sv).
const ACC_SHIFT: i32 = 17;
/// Digital full scale: a complex sample of magnitude 32767 (the DAC's
/// 16-bit input, MSB aligned); 0 dBFS = a full-scale complex tone.
const FS: f64 = 32767.0;

/// The mean power of the core's output relative to a full-scale complex
/// tone, dB: the modulated signal (random QPSK symbols through the
/// interpolator; 8PSK the same: independent zero-mean symbols of the same
/// radius, 32767 on one axis or 23170 on both), or the carrier-only tone (constant symbols: the DC gain
/// of the taps). The CIC's gain (R^2 / 2^shift, divided out in the taps)
/// is put back; its droop compensation leaves the passband level as is.
pub fn level_dbfs(s: &TxSetup, carrier_only: bool) -> f64 {
    let p = s.rrc_p.max(1) as usize;
    let cic = if s.cic_r >= 2 { (s.cic_r * s.cic_r) as f64 / (1u64 << cic_shift_for(s.cic_r)) as f64 } else { 1.0 };
    let g = cic / 2f64.powi(ACC_SHIFT);
    let n = s.coefs.len().min(p * TPP);
    let pw = if carrier_only {
        // every phase sums its taps; the mean over the phases
        let mut acc = 0.0;
        for q in 0..p {
            let sum: f64 = (0..TPP).filter(|j| q + p * j < n).map(|j| s.coefs[q + p * j] as f64).sum();
            acc += (SYM_A * sum * g).powi(2) * 2.0;
        }
        acc / p as f64
    } else {
        // independent +-A symbols on each axis: A^2 x the taps' energy per phase
        let e: f64 = s.coefs[..n].iter().map(|&c| (c as f64).powi(2)).sum::<f64>() / p as f64;
        2.0 * SYM_A * SYM_A * e * g * g
    };
    10.0 * (pw / (FS * FS)).log10()
}

/// The output estimate at `atten_db` (`tx.status.power`, `GET /api/tx/0`
/// `power`): the digital level, the attenuation, their difference
/// (`rel_db`: dB relative to a 0 dBFS signal at 0 dB attenuation), and dBm
/// only with a calibration.
pub fn power_json(c: &TxConfig, fs: f64, atten_db: f64, carrier_only: bool) -> Value {
    let level = super::slot::tx_params(c, fs).ok().map(|(_, s)| level_dbfs(&s, carrier_only));
    let rel = level.map(|l| l - atten_db);
    let cal = c.power_cal.as_ref().and_then(|p| p.dbm_0dbfs_at(c.freq_hz));
    json!({
        "atten_db": atten_db,
        "level_dbfs": level.map(|l| round(l, 2)),
        "carrier_only": carrier_only,
        "rel_db": rel.map(|r| round(r, 2)),
        "calibrated": cal.is_some(),
        "cal_dbm_0dbfs": cal.map(|v| round(v, 2)),
        "dbm": match (cal, rel) {
            (Some(k), Some(r)) => json!(round(k + r, 1)),
            _ => Value::Null,
        },
        "note": c.power_cal.as_ref().map(|p| p.note.clone()).filter(|n| !n.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PowerCal;

    fn setup(sym_rate: f64, rolloff: f64) -> TxSetup {
        let c = TxConfig { sym_rate, rolloff, ..Default::default() };
        super::super::slot::tx_params(&c, 12e6).unwrap().1
    }

    /// The analytic level against the interpolator run on random QPSK.
    #[test]
    fn level_matches_a_simulation() {
        for (sr, ro) in [(1e6, 0.35), (333000.0, 0.20), (2e6, 0.25)] {
            let s = setup(sr, ro);
            assert_eq!(s.cic_r, 1);
            let p = s.rrc_p as usize;
            let mut x = 0x1234_5678u32;
            let mut syms = vec![(0.0f64, 0.0f64); TPP];
            let (mut acc, mut n) = (0.0f64, 0usize);
            for k in 0..20000 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                syms.rotate_right(1);
                syms[0] = (if x & 1 == 1 { SYM_A } else { -SYM_A }, if x & 2 == 2 { SYM_A } else { -SYM_A });
                if k < TPP {
                    continue;
                }
                for q in 0..p {
                    let (mut i, mut qq) = (0.0, 0.0);
                    for (j, sym) in syms.iter().enumerate() {
                        let c = s.coefs[q + p * j] as f64;
                        i += c * sym.0;
                        qq += c * sym.1;
                    }
                    let (i, qq) = (i / 131072.0, qq / 131072.0);
                    assert!(i.abs() < 0.8 * FS + 1.0 && qq.abs() < 0.8 * FS + 1.0, "peak below 0.8 FS");
                    acc += i * i + qq * qq;
                    n += 1;
                }
            }
            let sim = 10.0 * (acc / n as f64 / (FS * FS)).log10();
            let l = level_dbfs(&s, false);
            eprintln!("{sr} S/s, roll-off {ro}: level {l:.2} dBFS (simulated {sim:.2}), tone {:.2} dBFS", level_dbfs(&s, true));
            assert!((sim - l).abs() < 0.1, "{sim} vs {l}");
            assert!(l < -1.0 && l > -10.0, "{l}");
            // an RRC passes a random symbol stream at the power of a constant one
            assert!((level_dbfs(&s, true) - l).abs() < 0.5);
        }
        // the CIC rates come out at the same level (the taps divide its gain out)
        let a = level_dbfs(&setup(1e6, 0.35), false);
        for sr in [33000.0, 66000.0, 125000.0] {
            let s = setup(sr, 0.35);
            assert!(s.cic_r >= 2);
            let l = level_dbfs(&s, false);
            assert!((l - a).abs() < 1.0, "{sr}: {l} vs {a}");
        }
    }

    #[test]
    fn dbm_only_with_a_calibration() {
        let mut c = TxConfig { sym_rate: 1e6, freq_hz: 2405.5e6, ..Default::default() };
        let v = power_json(&c, 12e6, 30.0, false);
        assert_eq!(v["calibrated"], false);
        assert!(v["dbm"].is_null());
        let rel = v["rel_db"].as_f64().unwrap();
        assert!((rel - (v["level_dbfs"].as_f64().unwrap() - 30.0)).abs() < 0.02);
        c.power_cal = Some(PowerCal { dbm_0dbfs: Some(8.0), ..Default::default() });
        let v = power_json(&c, 12e6, 30.0, false);
        assert!((v["dbm"].as_f64().unwrap() - (8.0 + rel)).abs() < 0.06);
        // per frequency, interpolated, flat beyond the ends
        let p = PowerCal { dbm_0dbfs: Some(0.0), points: vec![[2400e6, 6.0], [2410e6, 4.0]], note: String::new() };
        assert_eq!(p.dbm_0dbfs_at(2405e6), Some(5.0));
        assert_eq!(p.dbm_0dbfs_at(2300e6), Some(6.0));
        assert_eq!(p.dbm_0dbfs_at(2500e6), Some(4.0));
        assert!(p.validate().is_ok());
        assert!(PowerCal::default().validate().is_err());
        assert!(PowerCal { points: vec![[2410e6, 1.0], [2400e6, 1.0]], ..Default::default() }.validate().is_err());
    }
}
