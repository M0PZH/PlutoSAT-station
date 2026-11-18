//! The background recorder end to end on the host, fed faster than real
//! time through its link (as the narrowband thread feeds it):
//!
//! * RADE: two overs of RADE V1 modem audio (rade_c's own speech sample)
//!   in white noise, with noise-only gaps: exactly the two overs are
//!   stored (audio with pre- and post-roll, latents re-demodulated back
//!   to the start of each over), the post-processing thread decodes them,
//!   and the speech's feature loss is close to that of rade_c's receiver
//!   decoding the same audio directly; the EOO bits arrive; the noise
//!   gaps are not recorded; a re-demodulation from the stored audio gives
//!   the same frames;
//! * SSB: the power gate records a signal over the noise floor with its
//!   pre-roll, hang time and post-roll.

use plutosatd::config::{NbCfg, RadioCfg, RecChannelCfg, RecorderCfg};
use plutosatd::hub::Hub;
use plutosatd::nb::Nb;
use plutosatd::queue::Limits;
use plutosatd::recorder::worker::Msg;
use plutosatd::recorder::Recorder;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The stream's start: now (the store's age limit applies).
fn t0_us() -> i64 {
    static T0: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *T0.get_or_init(|| plutosatd::util::unix_us() - 60_000_000)
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("plutosatd-rec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn recorder(dir: &PathBuf, ch: RecChannelCfg) -> (Recorder, Nb) {
    let hub = Arc::new(Hub::new(Limits::from(&plutosatd::config::WsCfg::default())));
    let nb = Nb::new(NbCfg::default(), RadioCfg::default(), hub.clone(), None);
    let cfg = RecorderCfg { dir: dir.to_string_lossy().into(), channels: vec![ch], ..Default::default() };
    cfg.validate().unwrap();
    (Recorder::new(cfg, hub, nb.shared.clone()), nb)
}

/// Feed 12 kHz audio as 30 ms blocks (and, with `meter`, 10 Hz level
/// readings of it), stamped as if read in real time from T0.
fn feed(rec_link: &plutosatd::recorder::RecLink, x: &[i16], meter: bool) {
    let mut c = 0usize;
    while c < x.len() {
        let n = 360.min(x.len() - c);
        let read_us = t0_us() + ((c + n) as i64 * 1_000_000) / 12_000 + 15_000;
        rec_link.push_wait(Msg::Audio { src: 1, counter: c as u64, samples: x[c..c + n].to_vec(), read_us, delay_us: 10_000 });
        c += n;
        if meter && c % 1200 == 0 {
            let p: f64 = x[c - 1200..c].iter().map(|&v| (v as f64 / 32768.0).powi(2)).sum::<f64>() / 1200.0;
            rec_link.push_wait(Msg::Meter { src: 1, counter: c as u64, level_dbfs: (10.0 * (2.0 * p).log10()) as f32 });
        }
    }
}

fn overs(r: &Recorder) -> Vec<Value> {
    r.overs_json(None, None, 100)["overs"].as_array().unwrap().iter().rev().cloned().collect()
}

fn wait_for(secs: f64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Gaussian noise (Box-Muller on an LCG).
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f64 {
        let mut u = || {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let (a, b) = (u(), u());
        (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()
    }
}

#[cfg(feature = "rade")]
mod rade {
    use super::*;
    use plutosat_rade::native::{encode_iq, feature_loss, DirectRx, NEOO};
    use plutosatd::recorder::rade::{decode, parse_sym, redemodulate};

    fn speech() -> Vec<f32> {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../plutosat-rade/third_party/rade_c/wav/brian_g8sez.wav");
        let b = std::fs::read(p).expect("RADE sources: run crates/plutosat-rade/fetch-sources.sh");
        b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect()
    }

    /// 8 kHz -> 12 kHz (windowed sinc, 32 taps a side).
    fn up12(x: &[f32]) -> Vec<f32> {
        let n = x.len() * 3 / 2;
        (0..n)
            .map(|m| {
                let t = m as f64 * 2.0 / 3.0;
                let k0 = t.floor() as i64;
                let mut s = 0.0;
                for k in k0 - 31..=k0 + 32 {
                    if k < 0 || k as usize >= x.len() {
                        continue;
                    }
                    let d = t - k as f64;
                    let sinc = if d.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * d).sin() / (std::f64::consts::PI * d) };
                    let w = 0.5 + 0.5 * (std::f64::consts::PI * d / 33.0).cos();
                    s += x[k as usize] as f64 * sinc * w;
                }
                s as f32
            })
            .collect()
    }

    #[test]
    fn rade_overs_in_noise_are_recorded_and_decoded() {
        if !plutosat_rade::native::test_available("rade_overs_in_noise_are_recorded_and_decoded") {
            return;
        }
        let s = speech();
        let bits: Vec<f32> = (0..NEOO).map(|k| if (k * 7) % 5 < 2 { 1.0 } else { -1.0 }).collect();
        let (iq1, sent1) = encode_iq(&s[..16000 * 6], None);
        let (iq2, sent2) = encode_iq(&s, Some(&bits));
        // real modem audio at 8 kHz, peaks near 0.3 of full scale
        let audio = |iq: &[[f32; 2]]| iq.iter().map(|v| v[0] * 0.5).collect::<Vec<f32>>();
        let (a1, a2) = (audio(&iq1), audio(&iq2));
        let gap = |s: f64| vec![0f32; (s * 8000.0) as usize];
        let mut x8: Vec<f32> = Vec::new();
        let start1 = 4 * 8000;
        x8.extend(gap(4.0));
        x8.extend(&a1);
        // over 1 has no EOO frame: cut it off (the receiver holds sync 3 s)
        x8.truncate(start1 + a1.len() - 1152);
        x8.extend(gap(6.0));
        let start2 = x8.len();
        x8.extend(&a2);
        x8.extend(gap(5.0));
        // white noise: SNR 8 dB in 3 kHz against the modem signal
        let sig_p = a2.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / a2.len() as f64;
        let sigma = (sig_p / 10f64.powf(0.8) * 4000.0 / 3000.0).sqrt();
        let mut nz = Noise(7);
        for v in x8.iter_mut() {
            *v += (sigma * nz.next()) as f32;
        }
        let x12: Vec<i16> = up12(&x8).iter().map(|v| (v * 32768.0).round().clamp(-32767.0, 32767.0) as i16).collect();

        let dir = tmpdir("rade");
        let ch = RecChannelCfg { id: "rade".into(), enabled: true, mode: "rade".into(), ..Default::default() };
        let (rec, _nb) = recorder(&dir, ch);
        let link = _nb.shared.recorders.lock().unwrap()[0].clone();
        feed(&link, &x12, false);
        // the stream ends: the recorder closes the over still open when stopped
        assert!(wait_for(120.0, || {
            let o = overs(&rec);
            o.len() == 2 && o.iter().all(|o| o["post"]["state"] == "done")
        }), "overs: {:#}", Value::Array(overs(&rec)));
        let o = overs(&rec);
        rec.shutdown();
        // the overs start with the pre-roll before the signal, end after it
        let t = |o: &Value, k: &str| o[k].as_f64().unwrap() - t0_us() as f64 / 1e6;
        let (s1, s2) = (start1 as f64 / 8000.0, start2 as f64 / 8000.0);
        eprintln!("{:#}", Value::Array(o.clone()));
        assert!((t(&o[0], "start") - (s1 - 2.0)).abs() < 0.3, "over 1 start {}", t(&o[0], "start"));
        assert!((t(&o[0], "signal_start") - s1).abs() < 0.25, "over 1 signal start {}", t(&o[0], "signal_start"));
        assert!((t(&o[1], "start") - (s2 - 2.0)).abs() < 0.3, "over 2 start {}", t(&o[1], "start"));
        let d2 = o[1]["duration_s"].as_f64().unwrap();
        let len2 = a2.len() as f64 / 8000.0;
        assert!((d2 - (len2 + 2.0 + 1.5)).abs() < 0.5, "over 2 duration {d2} (signal {len2})");
        // over 1 ends without EOO: its audio ends 1.5 s after the last good frame, not 3 s later
        let d1 = o[0]["duration_s"].as_f64().unwrap();
        let len1 = (a1.len() - 1152) as f64 / 8000.0;
        assert!((d1 - (len1 + 2.0 + 1.5)).abs() < 0.6, "over 1 duration {d1} (signal {len1})");
        // re-demodulated to the start: no more than one frame missing
        let i2 = &o[1]["info"];
        assert!(i2["frames_backfilled"].as_u64().unwrap() >= 3, "{i2}");
        assert_eq!(i2["eoo"], true);
        // V1's EOO bits are uncoded QPSK with a simple phase EQ: at 8 dB a
        // tenth of them are wrong (all right on a clean channel: plutosat-rade's
        // eoo_bits_arrive); FreeDV codes its callsign on top
        let want: String = bits.iter().map(|&b| if b > 0.0 { '1' } else { '0' }).collect();
        let got = i2["eoo_bits"].as_str().unwrap();
        let agree = got.chars().zip(want.chars()).filter(|(a, b)| a == b).count();
        assert!(agree >= NEOO * 8 / 10, "EOO bits {agree}/{NEOO} right");

        // the decoded speech against rade_c's whole receiver decoding the
        // same stretch of audio directly
        let spans = [(start1, a1.len() - 1152), (start2, a2.len())];
        for (k, sent) in [&sent1, &sent2].iter().enumerate() {
            let d = dir.join(o[k]["id"].as_str().unwrap());
            let recs = parse_sym(&std::fs::read(d.join("rade.sym")).unwrap()).unwrap();
            let r = decode(&recs, None, true).unwrap();
            let (loss, _) = feature_loss(sent, &r.features);
            let (a, n) = spans[k];
            let mut direct = DirectRx::new(8000, 16000);
            direct.push(&x8[a - 8000..(a + n + 8000).min(x8.len())]);
            let (dloss, _) = feature_loss(sent, &direct.features());
            eprintln!("over {k}: {} frames, loss {loss:.3}; direct decode {} frames, loss {dloss:.3}", r.frames, direct.features().len() / 432);
            assert!(loss < 0.2 && loss <= dloss + 0.02, "over {k}: loss {loss}, direct {dloss}");
            assert!(std::fs::metadata(d.join("speech.wav")).unwrap().len() > 16000 * 2 * 4);
            // the same audio demodulated again offline: the same frames
            let (_, audio) = plutosatd::recorder::store::read_wav(&d.join("audio.wav")).unwrap();
            let (re, shift, _) = redemodulate(&audio, &[0.0, -80.0, 80.0]);
            assert_eq!(shift, 0.0);
            let good = |v: &[plutosatd::recorder::rade::Record]| v.iter().filter(|r| !r.eoo).count() as i64;
            let span = |v: &[plutosatd::recorder::rade::Record]| (v.first().map(|r| r.pos), v.last().map(|r| r.pos), v.iter().filter(|r| r.backfilled).count());
            assert!((good(&re) - good(&recs)).abs() <= 1, "redemod {} frames {:?}, real time {} {:?}", good(&re), span(&re), good(&recs), span(&recs));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn ssb_gate_records_the_signal_with_pre_and_post_roll() {
    // 20 s of noise at -100 dBFS / Hz-ish, a 4 s tone burst 20 dB up, 10 s noise
    let mut nz = Noise(3);
    let n = 34 * 12_000;
    let x: Vec<i16> = (0..n)
        .map(|i| {
            let t = i as f64 / 12_000.0;
            let s = if (20.0..24.0).contains(&t) { 3000.0 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin() } else { 0.0 };
            (s + 300.0 * nz.next()) as i16
        })
        .collect();
    let dir = tmpdir("ssb");
    let ch = RecChannelCfg { id: "ssb1".into(), enabled: true, mode: "usb".into(), pre_roll_s: 2.0, post_roll_s: 1.0, hang_s: 2.0, ..Default::default() };
    let (rec, nb) = recorder(&dir, ch);
    let link = nb.shared.recorders.lock().unwrap()[0].clone();
    feed(&link, &x, true);
    assert!(wait_for(20.0, || overs(&rec).iter().any(|o| o["state"] == "done")), "{:#} {:#}", Value::Array(overs(&rec)), rec.status_json());
    let o = overs(&rec);
    assert_eq!(o.len(), 1, "{o:?}");
    let t = |k: &str| o[0][k].as_f64().unwrap() - t0_us() as f64 / 1e6;
    eprintln!("{:#}", o[0]);
    assert!((t("signal_start") - 19.9).abs() < 0.25, "signal start {}", t("signal_start"));
    assert!((t("start") - 17.9).abs() < 0.25, "start {}", t("start"));
    // 2 s pre-roll + 4 s + 1 s post-roll (the hang is not recorded on top)
    let d = o[0]["duration_s"].as_f64().unwrap();
    assert!((d - 7.1).abs() < 0.4, "duration {d}");
    assert_eq!(o[0]["post"]["state"], "none");
    assert!(o[0]["info"]["floor_dbfs"].as_f64().unwrap() < -30.0);
    let (rate, a) = plutosatd::recorder::store::read_wav(&dir.join(o[0]["id"].as_str().unwrap()).join("audio.wav")).unwrap();
    assert_eq!(rate, 8000);
    assert!((a.len() as f64 / 8000.0 - d).abs() < 0.01);
    rec.shutdown();
    std::fs::remove_dir_all(&dir).unwrap();
}
