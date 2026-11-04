//! Subtraction quality: residual power after subtracting a decoded,
//! noise-free signal (`ft8_subtract [ft8|ft4] DRIFT_HZ`).
use plutosat_ft8::message::{pack, CallHashes};
use plutosat_ft8::wave::{generate_slot, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode: Mode = a.get(1).map(|s| s.parse().unwrap()).unwrap_or(Mode::Ft8);
    let drift: f32 = a.get(2).map(|s| s.parse().unwrap()).unwrap_or(0.0);
    for (f, dt) in [
        (1000.0f32, 0.0f32),
        (1234.56, 0.123),
        (777.7, -0.77),
        (2500.1, 0.9),
    ] {
        let p = pack("CQ K1ABC FN42", &mut CallHashes::default()).unwrap();
        let s = TestSignal {
            mode,
            payload: p,
            freq_hz: f,
            dt,
            snr_db: 0.0,
            drift_hz: drift,
        };
        let clean = generate_slot(mode, std::slice::from_ref(&s), false, 1);
        let mut noisy = generate_slot(mode, &[s], true, 1);
        let mut dec = Decoder::new(DecoderConfig {
            passes: 1,
            ..DecoderConfig::new(mode)
        });
        let ds = dec.decode(&noisy, 0);
        let d = &ds[0];
        let p0: f64 = clean.iter().map(|&v| (v * v) as f64).sum();
        let mut x = clean.clone();
        dec.subtract(&mut x, d);
        let p1: f64 = x.iter().map(|&v| (v * v) as f64).sum();
        let noise: Vec<f32> = noisy.iter().zip(&clean).map(|(a, b)| a - b).collect();
        dec.subtract(&mut noisy, d);
        let p2: f64 = noisy
            .iter()
            .zip(&noise)
            .map(|(a, b)| ((a - b) * (a - b)) as f64)
            .sum();
        let mut dt_true = d.clone();
        dt_true.freq_hz = f;
        dt_true.dt = dt;
        let mut x = clean.clone();
        dec.subtract(&mut x, &dt_true);
        let p3: f64 = x.iter().map(|&v| (v * v) as f64).sum();
        let mut dt_only = d.clone();
        dt_only.dt = dt;
        let mut x = clean.clone();
        dec.subtract(&mut x, &dt_only);
        let p4: f64 = x.iter().map(|&v| (v * v) as f64).sum();
        println!(
            "   true f,dt: {:.1} dB; true dt only: {:.1} dB",
            10.0 * (p3 / p0).log10(),
            10.0 * (p4 / p0).log10()
        );
        println!(
            "f {f:7.2} dt {dt:+.3}: est f {:.3} dt {:+.4}; residual clean {:.1} dB, noisy {:.1} dB",
            d.freq_hz,
            d.dt,
            10.0 * (p1 / p0).log10(),
            10.0 * (p2 / p0).log10()
        );
    }
}
