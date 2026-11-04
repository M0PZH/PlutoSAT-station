//! Decoding with the true frequency and time given (no candidate
//! search): an upper bound for the full decoder. `ft8_at MODE SNR TRIALS`.
use plutosat_ft8::message::{pack, CallHashes};
use plutosat_ft8::wave::{generate_slot, Rng, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode: Mode = a[1].parse().unwrap();
    let snr: f32 = a[2].parse().unwrap();
    let trials: usize = a[3].parse().unwrap();
    let osd: usize = a.get(4).map(|v| v.parse().unwrap()).unwrap_or(0);
    let mut dec = Decoder::new(DecoderConfig {
        osd_order: osd,
        ..DecoderConfig::new(mode)
    });
    let mut rng = Rng::new(7);
    let (mut ok, mut full) = (0, 0);
    for t in 0..trials {
        let p = pack("K1ABC W9XYZ EN37", &mut CallHashes::default()).unwrap();
        let f = 500.0 + 2000.0 * rng.uniform() as f32;
        let dt = rng.uniform() as f32 - 0.5;
        let s = TestSignal {
            mode,
            payload: p,
            freq_hz: f,
            dt,
            snr_db: snr,
            drift_hz: 0.0,
        };
        let x = generate_slot(mode, &[s], true, 99 + t as u64);
        if dec.decode_at(&x, 0, f, dt).is_some() {
            ok += 1;
        }
        if !dec.decode(&x, 0).is_empty() {
            full += 1;
        }
    }
    println!(
        "{} {snr}: given f,dt {:.3}, full search {:.3}",
        mode.name(),
        ok as f64 / trials as f64,
        full as f64 / trials as f64
    );
}
