//! How much frequency drift over one transmission the FT8 decoder takes
//! (run by hand: `cargo test --release -p plutosatd --test ft8_drift_survey
//! -- --ignored --nocapture`). Measured 2026-11-18: 10 of 10 decoded up to
//! 8 Hz over the 12.64 s transmission (-5 and -12 dB SNR), none from 12 Hz.
//! The beacon lock's catch-up rate (`beacon.slew_hz_s` 0.5 Hz/s: 6.3 Hz per
//! transmission) is chosen below that.

use plutosat_ft8::wave::{generate_slot, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

#[test]
#[ignore]
fn ft8_drift_tolerance() {
    let (payload, _) = plutosat_ft8::encode(Mode::Ft8, "CQ DL1SIM JO62", &mut Default::default()).unwrap();
    for snr in [-5.0f32, -12.0] {
        for drift in [0.0f32, 2.0, 4.0, 6.0, 8.0, 12.0, 20.0, 40.0] {
            let mut ok = 0;
            for seed in 0..10 {
                let s = TestSignal { mode: Mode::Ft8, payload, freq_hz: 1000.0, dt: 0.0, snr_db: snr, drift_hz: drift };
                let x = generate_slot(Mode::Ft8, &[s], true, seed);
                let mut d = Decoder::new(DecoderConfig::new(Mode::Ft8));
                if d.decode(&x, 0).iter().any(|r| r.message.text == "CQ DL1SIM JO62") {
                    ok += 1;
                }
            }
            eprintln!("snr {snr} drift {drift} Hz over the transmission: {ok}/10");
        }
    }
}
