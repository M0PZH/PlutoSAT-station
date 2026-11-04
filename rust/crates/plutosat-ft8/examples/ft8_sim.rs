//! Decode probability vs SNR on simulated slots (AWGN):
//! `ft8_sim [ft8|ft4] SNR_FROM SNR_TO TRIALS [passes] [osd] [nsig]`.
//! Each trial is one slot with `nsig` (default 1) random messages at random
//! frequency (300..2700 Hz), dt in -0.5..0.5 s. Prints, per SNR: decode
//! fraction, mean / sd of the SNR estimate and of the dt / freq errors,
//! false decodes, decode time.
use plutosat_ft8::message::{pack, CallHashes};
use plutosat_ft8::wave::{generate_slot, Rng, TestSignal};
use plutosat_ft8::{Decoder, DecoderConfig, Mode};
use std::time::Instant;

fn random_call(r: &mut Rng) -> String {
    // no Q prefixes (they print as 3X..., the Guinea work-around)
    let l = |r: &mut Rng| (b'A' + (r.next_u64() % 16) as u8) as char;
    let d = |r: &mut Rng| (b'0' + (r.next_u64() % 10) as u8) as char;
    match r.next_u64() % 3 {
        0 => format!("{}{}{}{}{}", l(r), d(r), l(r), l(r), l(r)),
        1 => format!("{}{}{}{}{}{}", l(r), l(r), d(r), l(r), l(r), l(r)),
        _ => format!("{}{}{}{}", l(r), d(r), l(r), l(r)),
    }
}

pub fn random_message(r: &mut Rng) -> String {
    let g = |r: &mut Rng| {
        format!(
            "{}{}{}{}",
            (b'A' + (r.next_u64() % 18) as u8) as char,
            (b'A' + (r.next_u64() % 18) as u8) as char,
            r.next_u64() % 10,
            r.next_u64() % 10
        )
    };
    match r.next_u64() % 4 {
        0 => format!("CQ {} {}", random_call(r), g(r)),
        1 => format!("{} {} {}", random_call(r), random_call(r), g(r)),
        2 => format!(
            "{} {} R-{:02}",
            random_call(r),
            random_call(r),
            1 + r.next_u64() % 24
        ),
        _ => format!("{} {} RR73", random_call(r), random_call(r)),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode: Mode = a[1].parse().unwrap();
    let s0: i32 = a[2].parse().unwrap();
    let s1: i32 = a[3].parse().unwrap();
    let trials: usize = a[4].parse().unwrap();
    let mut cfg = DecoderConfig::new(mode);
    if let Some(p) = a.get(5) {
        cfg.passes = p.parse().unwrap();
    }
    if let Some(o) = a.get(6) {
        cfg.osd_order = o.parse().unwrap();
    }
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
    if let Some(v) = env("SYNCMIN") {
        cfg.sync_min = v;
    }
    if let Some(v) = env("CAND") {
        cfg.max_candidates = v as usize;
    }
    if let Some(v) = env("OSR") {
        cfg.time_osr = v as usize;
    }
    if let Some(v) = env("OSDPAIRS") {
        cfg.osd_pairs = v as usize;
    }
    if let Some(v) = env("OSDDIST") {
        cfg.osd_max_distance = v;
    }
    let nsig: usize = a.get(7).map(|v| v.parse().unwrap()).unwrap_or(1);
    let mut dec = Decoder::new(cfg);
    let mut rng = Rng::new(42);
    println!(
        "# {} snr  P(decode)  snr_est(mean sd)  dt_err(sd)  f_err(sd)  false  osd  t/slot",
        mode.name()
    );
    for snr in s0..=s1 {
        let (mut ok, mut fals, mut nosd) = (0, 0, 0);
        let mut est = Vec::new();
        let mut dterr = Vec::new();
        let mut ferr = Vec::new();
        let mut tsum = 0.0;
        for t in 0..trials {
            let mut sigs = Vec::new();
            let mut texts = Vec::new();
            for k in 0..nsig {
                let text = random_message(&mut rng);
                let p = pack(&text, &mut CallHashes::default()).unwrap();
                let span = 2400.0 / nsig as f32;
                let f = 300.0 + k as f32 * span + (rng.uniform() as f32) * (span - 60.0);
                let dt = env("DT").unwrap_or((rng.uniform() as f32 - 0.5) * 1.0);
                let drift = env("DRIFT").unwrap_or(0.0);
                sigs.push(TestSignal {
                    mode,
                    payload: p,
                    freq_hz: f,
                    dt,
                    snr_db: snr as f32,
                    drift_hz: drift,
                });
                texts.push(text);
            }
            let x: Vec<f32> = generate_slot(mode, &sigs, true, 1000 + t as u64 * 7919 + snr as u64)
                .iter()
                .map(|v| v * 100.0)
                .collect();
            dec.hashes().clear();
            let t0 = Instant::now();
            let ds = dec.decode(&x, 0);
            tsum += t0.elapsed().as_secs_f64();
            for d in &ds {
                if let Some(k) = texts.iter().position(|m| *m == d.message.text) {
                    ok += 1;
                    est.push(d.snr_db as f64);
                    dterr.push((d.dt - sigs[k].dt) as f64);
                    ferr.push((d.freq_hz - sigs[k].freq_hz) as f64);
                    if d.osd {
                        nosd += 1;
                        if std::env::var("OSDLOG").is_ok() {
                            eprintln!("true-osd hard {}", d.hard_errors);
                        }
                    }
                } else {
                    fals += 1;
                    eprintln!(
                        "false: {} (osd {}, hard {})",
                        d.message.text, d.osd, d.hard_errors
                    );
                }
            }
        }
        let ms = |v: &Vec<f64>| {
            let n = v.len().max(1) as f64;
            let m = v.iter().sum::<f64>() / n;
            let s = (v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / n).sqrt();
            (m, s)
        };
        let (em, es) = ms(&est);
        let (dm, ds) = ms(&dterr);
        let (fm, fs) = ms(&ferr);
        println!(
            "{snr:4}  {:6.3}  {em:6.1} {es:4.1}  {dm:+.3} {ds:.3}  {fm:+.2} {fs:.2}  {fals}  {nosd}  {:.3}",
            ok as f64 / (trials * nsig) as f64,
            tsum / trials as f64
        );
    }
}
