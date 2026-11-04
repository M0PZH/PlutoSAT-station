//! Decodes WAV files: `ft8_decode [--ft4] [--passes N] [--cand N] [--osd N] [--json] FILE...`
//! Prints one line per decode (WSJT-X style: snr dt freq message) and
//! the decode time per file.
use plutosat_ft8::ffi::{decodes_to_json, to_12k};
use plutosat_ft8::wav::read_wav;
use plutosat_ft8::{Decoder, DecoderConfig, Mode};
use std::time::Instant;

fn main() {
    let mut mode = Mode::Ft8;
    let mut files = Vec::new();
    let mut passes = None;
    let mut cand = None;
    let mut osd = None;
    let mut json = false;
    let mut osr: Option<usize> = None;
    let mut pairs: Option<usize> = None;
    let mut fmin: Option<f32> = None;
    let mut fmax: Option<f32> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--ft4" => mode = Mode::Ft4,
            "--passes" => passes = args.next().and_then(|v| v.parse().ok()),
            "--cand" => cand = args.next().and_then(|v| v.parse().ok()),
            "--osd" => osd = args.next().and_then(|v| v.parse().ok()),
            "--json" => json = true,
            "--osr" => osr = args.next().and_then(|v| v.parse().ok()),
            "--pairs" => pairs = args.next().and_then(|v| v.parse().ok()),
            "--fmin" => fmin = args.next().and_then(|v| v.parse().ok()),
            "--fmax" => fmax = args.next().and_then(|v| v.parse().ok()),
            _ => files.push(a),
        }
    }
    let mut cfg = DecoderConfig::new(mode);
    if let Some(p) = passes {
        cfg.passes = p;
    }
    if let Some(c) = cand {
        cfg.max_candidates = c;
    }
    if let Some(f) = fmin {
        cfg.freq_min = f;
    }
    if let Some(f) = fmax {
        cfg.freq_max = f;
    }
    if let Some(o) = osr {
        cfg.time_osr = o;
    }
    if let Some(o) = pairs {
        cfg.osd_pairs = o;
    }
    if let Some(o) = osd {
        cfg.osd_order = o;
    }
    let mut dec = Decoder::new(cfg);
    let mut total = 0.0;
    for f in &files {
        let bytes = std::fs::read(f).unwrap_or_else(|e| panic!("{f}: {e}"));
        let (x, rate) = read_wav(&bytes).unwrap();
        let x = to_12k(&x, rate as f32);
        let t = Instant::now();
        let ds = dec.decode(&x, 0);
        let el = t.elapsed().as_secs_f64();
        total += el;
        if json {
            println!("{}", decodes_to_json(&ds));
        } else {
            println!("# {f}: {} decodes in {:.3} s", ds.len(), el);
            if std::env::var_os("STATS").is_some() {
                println!("# {:?}", dec.stats());
            }
            for d in &ds {
                println!(
                    "{:4.0} {:5.1} {:5.0} ~  {}{}{}",
                    d.snr_db,
                    d.dt,
                    d.freq_hz,
                    d.message.text,
                    if d.osd { "  [osd]" } else { "" },
                    if d.suspect { " ?" } else { "" }
                );
            }
        }
    }
    eprintln!("total decode time {:.3} s for {} files", total, files.len());
}
