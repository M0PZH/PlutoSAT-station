//! Real recordings: decodes every `*.wav` under `$FT8_WAV_DIR` (e.g. the
//! test set of ft8_lib, which comes with WSJT-X's decodes as `*.txt`) and
//! compares with the reference where present. Skipped when the variable
//! is not set. Run with `--release` (debug builds are slow):
//!
//! ```text
//! FT8_WAV_DIR=/path/to/wav cargo test --release -p plutosat-ft8 --test wav -- --nocapture
//! ```
use plutosat_ft8::ffi::to_12k;
use plutosat_ft8::message::{pack, payload_from_bytes, unpack, CallHashes};
use plutosat_ft8::wav::read_wav;
use plutosat_ft8::{Decoder, DecoderConfig, Mode};
use std::path::{Path, PathBuf};

fn wavs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    v.sort();
    for p in v {
        if p.is_dir() {
            wavs(&p, out);
        } else if p.extension().map(|e| e == "wav").unwrap_or(false) {
            out.push(p);
        }
    }
}

fn norm(t: &str) -> String {
    // hashed calls print as <...> when unknown; compare without them
    let mut s = String::new();
    let mut inside = false;
    for c in t.chars() {
        match c {
            '<' => {
                inside = true;
                s.push_str("<...>");
            }
            '>' => inside = false,
            _ if inside => {}
            _ => s.push(c),
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn recordings() {
    let Ok(dir) = std::env::var("FT8_WAV_DIR") else {
        eprintln!("FT8_WAV_DIR not set: skipping the recording test");
        return;
    };
    let mut files = Vec::new();
    wavs(Path::new(&dir), &mut files);
    let mut dec = Decoder::new(DecoderConfig::new(Mode::Ft8));
    let (mut nref, mut nhit, mut nextra, mut nrepack, mut nrepack_ok, mut nalign) =
        (0, 0, 0, 0, 0, 0);
    for f in &files {
        let (x, rate) = read_wav(&std::fs::read(f).unwrap()).unwrap();
        let x = to_12k(&x, rate as f32);
        let ds = dec.decode(&x, 0);
        // the payload of every decode must be what packing its text gives
        for d in &ds {
            if d.message.text.contains("<...>") {
                continue;
            }
            nrepack += 1;
            let mut h = CallHashes::default();
            match pack(&d.message.text, &mut h) {
                Ok(p) if p == payload_from_bytes(&d.payload) => nrepack_ok += 1,
                // type 4: some programs left-align the 58-bit call; same text
                Ok(p)
                    if d.message.fields.i3 == 4
                        && unpack(&p, &mut h.clone()).map(|m| m.text)
                            == Some(d.message.text.clone()) =>
                {
                    nrepack_ok += 1;
                    nalign += 1;
                }
                r => eprintln!(
                    "repack mismatch: '{}' ({:?}) got {:?} want {:?}",
                    d.message.text,
                    r.as_ref().err(),
                    r.as_ref().map(plutosat_ft8::message::payload_to_bytes).ok(),
                    d.payload
                ),
            }
        }
        let txt = f.with_extension("txt");
        let Ok(reference) = std::fs::read_to_string(&txt) else {
            continue;
        };
        let ours: Vec<String> = ds.iter().map(|d| norm(&d.message.text)).collect();
        let mut used = vec![false; ours.len()];
        for line in reference.lines() {
            let Some(p) = line.find('~') else { continue };
            let r = norm(&line[p + 1..]);
            nref += 1;
            if let Some(i) = (0..ours.len())
                .find(|&i| !used[i] && (r == ours[i] || r.starts_with(&format!("{} ", ours[i]))))
            {
                used[i] = true;
                nhit += 1;
            }
        }
        nextra += used.iter().filter(|&&u| !u).count();
    }
    eprintln!(
        "{} files: {nhit} of {nref} WSJT-X decodes found ({:.1} %), {nextra} others; {nrepack_ok}/{nrepack} payloads re-pack identically ({nalign} type-4 with the other c58 alignment)",
        files.len(),
        100.0 * nhit as f64 / nref.max(1) as f64
    );
    assert_eq!(
        nrepack_ok, nrepack,
        "packing must reproduce the received payloads"
    );
    if nref > 0 {
        assert!(
            nhit as f64 >= 0.85 * nref as f64,
            "too few of the reference decodes found"
        );
    }
}
