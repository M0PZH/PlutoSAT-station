//! Decode probability vs SNR (AWGN, one signal per slot, random message,
//! frequency and time offset). Slow: run in release mode,
//!
//! ```text
//! cargo test --release -p plutosat-ft8 --test snr_curve -- --ignored --nocapture
//! ```
//! (FT8_TRIALS=n sets the slots per SNR step, default 100).
use plutosat_ft8::message::{pack, unpack, CallHashes};
use plutosat_ft8::wave::{generate_slot, Rng, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

fn curve(mode: Mode, snrs: std::ops::RangeInclusive<i32>) -> Vec<(i32, f64, usize)> {
    let trials: usize = std::env::var("FT8_TRIALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let mut dec = Decoder::new(DecoderConfig {
        passes: 1,
        ..DecoderConfig::new(mode)
    });
    let mut rng = Rng::new(2024);
    let calls = [
        "K1ABC", "W9XYZ", "DL1ABC", "G4XYZ", "JA1AB", "VK2XY", "PY2AB", "EA5ZZ", "OH8XX", "ZS6AB",
    ];
    let mut out = Vec::new();
    for snr in snrs {
        let (mut ok, mut false_dec) = (0, 0);
        for t in 0..trials {
            let a = calls[(rng.next_u64() % 10) as usize];
            let b = calls[(rng.next_u64() % 10) as usize];
            let text = match rng.next_u64() % 3 {
                0 => format!("CQ {a} FN{:02}", rng.next_u64() % 100),
                1 => format!("{a} {b} -{:02}", 1 + rng.next_u64() % 20),
                _ => format!("{a} {b} RR73"),
            };
            let p = pack(&text, &mut CallHashes::default()).unwrap();
            let want = unpack(&p, &mut CallHashes::default()).unwrap().text;
            let f = 300.0 + 2400.0 * rng.uniform() as f32;
            let dt = rng.uniform() as f32 - 0.5;
            let s = TestSignal {
                mode,
                payload: p,
                freq_hz: f,
                dt,
                snr_db: snr as f32,
                drift_hz: 0.0,
            };
            let x = generate_slot(
                mode,
                &[s],
                true,
                10_000 + 1000 * (snr + 40) as u64 + t as u64,
            );
            dec.hashes().clear();
            for d in dec.decode(&x, 0) {
                if d.message.text == want {
                    ok += 1;
                } else {
                    false_dec += 1;
                }
            }
        }
        out.push((snr, ok as f64 / trials as f64, false_dec));
    }
    out
}

fn report(mode: Mode, c: &[(i32, f64, usize)]) -> f64 {
    println!(
        "{} decode probability (one pass, BP + OSD), AWGN, SNR in 2500 Hz:",
        mode.name()
    );
    for &(s, p, f) in c {
        println!(
            "  {s:4} dB  {p:5.2}  {}  false {f}",
            "#".repeat((p * 40.0).round() as usize)
        );
    }
    // 50 % point by linear interpolation
    let mut th = f64::NAN;
    for w in c.windows(2) {
        if w[0].1 < 0.5 && w[1].1 >= 0.5 {
            th = w[0].0 as f64 + (0.5 - w[0].1) / (w[1].1 - w[0].1);
        }
    }
    println!("  50 % at {th:.1} dB");
    th
}

#[test]
#[ignore]
fn ft8_curve() {
    let c = curve(Mode::Ft8, -24..=-16);
    let th = report(Mode::Ft8, &c);
    assert!(th < -19.5, "FT8 threshold {th}");
}

#[test]
#[ignore]
fn ft4_curve() {
    let c = curve(Mode::Ft4, -20..=-12);
    let th = report(Mode::Ft4, &c);
    assert!(th < -14.5, "FT4 threshold {th}");
}
