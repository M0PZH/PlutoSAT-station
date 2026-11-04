//! Decode time per slot on generated audio:
//! `ft8_bench [ft8|ft4] NSIG SNR PASSES REPEAT`. Also times the pieces.
use plutosat_ft8::message::{pack, CallHashes};
use plutosat_ft8::wave::{generate_slot, phase_track, tones, Rng, TestSignal, SAMPLE_RATE};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode: Mode = a.get(1).map(|s| s.parse().unwrap()).unwrap_or(Mode::Ft8);
    let nsig: usize = a.get(2).map(|s| s.parse().unwrap()).unwrap_or(20);
    let snr: f32 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(-12.0);
    let passes: usize = a.get(4).map(|s| s.parse().unwrap()).unwrap_or(3);
    let rep: usize = a.get(5).map(|s| s.parse().unwrap()).unwrap_or(3);
    let mut rng = Rng::new(5);
    let mut sigs = Vec::new();
    for k in 0..nsig {
        let text = format!(
            "CQ K{}AB{} FN{:02}",
            k % 10,
            (b'A' + (k / 10) as u8) as char,
            k
        );
        let p = pack(&text, &mut CallHashes::default()).unwrap();
        let f = 200.0 + k as f32 * (2800.0 / nsig.max(1) as f32) + 20.0 * rng.uniform() as f32;
        sigs.push(TestSignal {
            mode,
            payload: p,
            freq_hz: f,
            dt: (rng.uniform() as f32 - 0.5) * 0.6,
            snr_db: snr + (k % 5) as f32 * 3.0,
            drift_hz: 0.0,
        });
    }
    let x: Vec<f32> = generate_slot(mode, &sigs, true, 9)
        .iter()
        .map(|v| v * 300.0)
        .collect();
    let mut dec = Decoder::new(DecoderConfig {
        passes,
        ..DecoderConfig::new(mode)
    });
    let mut best = f64::MAX;
    let mut n = 0;
    for _ in 0..rep {
        let t = Instant::now();
        let ds = dec.decode(&x, 0);
        best = best.min(t.elapsed().as_secs_f64());
        n = ds.len();
    }
    println!("{} {nsig} signals at {snr}..{} dB, {passes} passes: {n} decoded, {:.3} s per slot (best of {rep})", mode.name(), snr + 12.0, best);
    println!("{:?}", dec.stats());
    let t = Instant::now();
    let tn = tones(mode, &sigs[0].payload);
    for _ in 0..10 {
        let (ph, _) = phase_track(mode, &tn, 1000.0, 0.0, SAMPLE_RATE as f64);
        std::hint::black_box(ph);
    }
    println!(
        "phase_track (12 kHz, one signal): {:.2} ms",
        t.elapsed().as_secs_f64() * 100.0
    );
    let ds = dec.decode(&x, 0);
    if ds.is_empty() {
        return;
    }
    let mut y = x.clone();
    let t = Instant::now();
    for d in &ds {
        dec.subtract(&mut y, d);
    }
    println!(
        "subtract: {:.2} ms per signal",
        t.elapsed().as_secs_f64() * 1000.0 / ds.len().max(1) as f64
    );
}
