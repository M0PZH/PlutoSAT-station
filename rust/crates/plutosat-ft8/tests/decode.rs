//! Encode -> channel -> decode tests on generated slots.
use plutosat_ft8::message::{pack, CallHashes};
use plutosat_ft8::wave::{generate_slot, Rng, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};

fn signal(mode: Mode, text: &str, f: f32, dt: f32, snr: f32, drift: f32) -> TestSignal {
    TestSignal {
        mode,
        payload: pack(text, &mut CallHashes::default()).unwrap(),
        freq_hz: f,
        dt,
        snr_db: snr,
        drift_hz: drift,
    }
}

fn decode(mode: Mode, sigs: &[TestSignal], seed: u64, passes: usize) -> Vec<plutosat_ft8::Decode> {
    // int16-like scale, as plutosat-dsp::nbdemod delivers
    let x: Vec<f32> = generate_slot(mode, sigs, true, seed)
        .iter()
        .map(|v| v * 300.0)
        .collect();
    let mut dec = Decoder::new(DecoderConfig {
        passes,
        ..DecoderConfig::new(mode)
    });
    dec.decode(&x, 1_700_000_000)
}

#[test]
fn ft8_single() {
    let s = signal(Mode::Ft8, "CQ K1ABC FN42", 1234.5, 0.3, -15.0, 0.0);
    let ds = decode(Mode::Ft8, &[s], 1, 1);
    assert_eq!(ds.len(), 1, "{ds:?}");
    let d = &ds[0];
    assert_eq!(d.message.text, "CQ K1ABC FN42");
    assert_eq!(d.message.fields.call_de.as_deref(), Some("K1ABC"));
    assert_eq!(d.message.fields.grid.as_deref(), Some("FN42"));
    assert_eq!(d.slot_time, 1_700_000_000);
    assert!(d.crc_ok);
    assert!((d.freq_hz - 1234.5).abs() < 0.5, "freq {}", d.freq_hz);
    assert!((d.dt - 0.3).abs() < 0.02, "dt {}", d.dt);
    assert!((d.snr_db + 15.0).abs() <= 2.0, "snr {}", d.snr_db);
}

#[test]
fn ft4_single() {
    let s = signal(Mode::Ft4, "K1ABC W9XYZ R-07", 1500.0, -0.2, -10.0, 0.0);
    let ds = decode(Mode::Ft4, &[s], 2, 1);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(ds[0].message.text, "K1ABC W9XYZ R-07");
    assert!((ds[0].freq_hz - 1500.0).abs() < 1.0);
    assert!((ds[0].dt + 0.2).abs() < 0.02);
    assert!((ds[0].snr_db + 10.0).abs() <= 2.0, "snr {}", ds[0].snr_db);
}

#[test]
fn clock_offset_and_drift() {
    for (dt, drift) in [(-1.0f32, 0.0f32), (1.0, 0.0), (0.0, 3.0), (0.5, -3.0)] {
        let s = signal(Mode::Ft8, "W9XYZ K1ABC -11", 800.0, dt, -15.0, drift);
        let ds = decode(Mode::Ft8, &[s], 3, 1);
        assert_eq!(ds.len(), 1, "dt {dt} drift {drift}: {ds:?}");
        assert!((ds[0].dt - dt).abs() < 0.05, "dt {dt}: {}", ds[0].dt);
    }
    let s = signal(Mode::Ft4, "W9XYZ K1ABC -11", 800.0, 0.8, -10.0, 2.0);
    assert_eq!(decode(Mode::Ft4, &[s], 4, 1).len(), 1);
}

#[test]
fn twenty_overlapping_signals() {
    // 20 signals at random frequencies in 200..3000 Hz (some overlap),
    // random time offsets, SNR -18..-2 dB
    let mut rng = Rng::new(77);
    let mut sigs = Vec::new();
    for k in 0..20 {
        let text = format!("CQ K{}X{} FN{:02}", k % 10, (b'A' + k as u8) as char, k);
        let f = 200.0 + 2750.0 * rng.uniform() as f32;
        let dt = (rng.uniform() as f32 - 0.5) * 1.6;
        let snr = -18.0 + 16.0 * rng.uniform() as f32;
        sigs.push(signal(Mode::Ft8, &text, f, dt, snr, 0.0));
    }
    let ds = decode(Mode::Ft8, &sigs, 5, 3);
    let texts: Vec<String> = sigs
        .iter()
        .map(|s| {
            plutosat_ft8::message::unpack(&s.payload, &mut CallHashes::default())
                .unwrap()
                .text
        })
        .collect();
    let found = texts
        .iter()
        .filter(|t| ds.iter().any(|d| &d.message.text == *t))
        .count();
    let false_decodes = ds
        .iter()
        .filter(|d| !texts.contains(&d.message.text))
        .count();
    eprintln!("{found} of 20 decoded, {false_decodes} false");
    assert!(found >= 18, "only {found} of 20 decoded");
    assert_eq!(false_decodes, 0);
}

#[test]
fn noise_only_gives_nothing() {
    for mode in [Mode::Ft8, Mode::Ft4] {
        for seed in 0..4 {
            let ds = decode(mode, &[], 1000 + seed, 1);
            assert!(
                ds.is_empty(),
                "{mode:?} seed {seed}: false decode {:?}",
                ds.iter().map(|d| &d.message.text).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn decode_at_known_frequency() {
    let s = signal(Mode::Ft8, "K1ABC W9XYZ RR73", 2000.0, 0.1, -17.0, 0.0);
    let x = generate_slot(Mode::Ft8, &[s], true, 6);
    let mut dec = Decoder::new(DecoderConfig::new(Mode::Ft8));
    let d = dec.decode_at(&x, 0, 2001.0, 0.0).expect("decode_at");
    assert_eq!(d.message.text, "K1ABC W9XYZ RR73");
}

#[test]
fn c_api_json() {
    use plutosat_ft8::ffi::*;
    let s = signal(Mode::Ft8, "CQ DX K1ABC FN42", 1000.0, 0.0, -10.0, 0.0);
    let x12 = generate_slot(Mode::Ft8, &[s], true, 7);
    // as the browser would deliver it: 48 kHz
    let mut x48 = vec![0f32; x12.len() * 4];
    for (i, v) in x48.iter_mut().enumerate() {
        let t = i as f32 / 4.0;
        let k = t as usize;
        let fr = t - k as f32;
        let a = x12[k];
        let b = x12.get(k + 1).copied().unwrap_or(a);
        *v = (a + (b - a) * fr) / 100.0;
    }
    unsafe {
        let h = ft8_decoder_new(0);
        let n = x48.len();
        let buf = ft8_alloc(n * 4) as *mut f32;
        std::ptr::copy_nonoverlapping(x48.as_ptr(), buf, n);
        let p = ft8_decode(h, buf, n, 48000.0, 1_700_000_015.0);
        let json = std::ffi::CStr::from_ptr(p as *const std::ffi::c_char)
            .to_str()
            .unwrap()
            .to_string();
        ft8_free(buf as *mut u8, n * 4);
        assert!(json.contains("\"text\":\"CQ DX K1ABC FN42\""), "{json}");
        assert!(json.contains("\"slot\":1700000015"), "{json}");
        assert!(json.contains("\"to\":\"CQ DX\""), "{json}");
        // streaming: 48 kHz blocks of 4096 samples, decoded at the slot end
        for c in x48.chunks(4096) {
            let b = ft8_alloc(c.len() * 4) as *mut f32;
            std::ptr::copy_nonoverlapping(c.as_ptr(), b, c.len());
            ft8_push(h, b, c.len(), 48000.0);
            ft8_free(b as *mut u8, c.len() * 4);
        }
        let p = ft8_decode_buffer(h, 1_700_000_030.0);
        let json2 = std::ffi::CStr::from_ptr(p as *const std::ffi::c_char)
            .to_str()
            .unwrap()
            .to_string();
        assert!(json2.contains("\"text\":\"CQ DX K1ABC FN42\""), "{json2}");
        assert_eq!(ft8_mode(h), 15000 * 2);
        let text = b"K1ABC W9XYZ -05";
        let mut nout = 0usize;
        let pcm = ft8_encode(h, text.as_ptr(), text.len(), 1500.0, &mut nout);
        assert_eq!(nout, 79 * 1920);
        assert!(!pcm.is_null());
        ft8_decoder_free(h);
    }
}
