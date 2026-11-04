//! A plain `extern "C"` API, used by the WebAssembly build (no
//! wasm-bindgen needed; see `js/ft8.js`) and usable from C.
//!
//! Memory: the host allocates input buffers with [`ft8_alloc`] and frees
//! them with [`ft8_free`]. Results are returned as a pointer to a
//! NUL-terminated UTF-8 JSON string owned by the decoder; it stays valid
//! until the next call on the same decoder.
//!
//! ```text
//! dec = ft8_decoder_new(0 /* FT8 */ or 1 /* FT4 */)
//! buf = ft8_alloc(n * 4); write n f32 samples (any rate, any scale)
//! json = ft8_decode(dec, buf, n, 48000.0, slot_unix_seconds)
//! ft8_free(buf, n * 4); ... ft8_decoder_free(dec)
//! ```

use crate::decode::{Decode, Decoder, DecoderConfig};
use crate::message::CallHashes;
use crate::wav::{decimate, resample};
use crate::wave::{Mode, SAMPLE_RATE};
use std::fmt::Write;

/// Decoder handle for the C API.
pub struct Ft8Handle {
    dec: Decoder,
    out: Vec<u8>,
    pcm: Vec<f32>,
    audio: Vec<f32>,
    audio_rate: f32,
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_opt(key: &str, v: &Option<String>, out: &mut String) {
    if let Some(s) = v {
        let _ = write!(out, ",\"{key}\":");
        json_str(s, out);
    }
}

/// One decode as a JSON object (the format the daemon and the web
/// front end share).
pub fn decode_to_json(d: &Decode, out: &mut String) {
    let f = &d.message.fields;
    let _ = write!(
        out,
        "{{\"mode\":\"{}\",\"slot\":{},\"dt\":{:.2},\"freq\":{:.1},\"snr\":{:.0},\"text\":",
        d.mode.name(),
        d.slot_time,
        d.dt,
        d.freq_hz,
        d.snr_db
    );
    json_str(&d.message.text, out);
    let _ = write!(
        out,
        ",\"kind\":\"{}\",\"i3\":{},\"n3\":{}",
        f.kind.name(),
        f.i3,
        f.n3
    );
    json_opt("to", &f.call_to, out);
    json_opt("de", &f.call_de, out);
    json_opt("to2", &f.call_to2, out);
    json_opt("grid", &f.grid, out);
    if let Some(r) = f.report {
        let _ = write!(out, ",\"report\":{r}");
    }
    if f.roger {
        out.push_str(",\"roger\":true");
    }
    json_opt("ack", &f.ack, out);
    json_opt("exchange", &f.exchange, out);
    if f.tu {
        out.push_str(",\"tu\":true");
    }
    json_opt("free", &f.text, out);
    let hex: String = d.payload.iter().map(|b| format!("{b:02x}")).collect();
    let _ = write!(
        out,
        ",\"payload\":\"{hex}\",\"crc_ok\":{},\"hard_errors\":{},\"osd\":{},\"suspect\":{},\"nsym\":{},\"pass\":{},\"sync\":{:.1}}}",
        d.crc_ok, d.hard_errors, d.osd, d.suspect, d.nsym, d.pass, d.sync
    );
}

/// All decodes as a JSON array.
pub fn decodes_to_json(ds: &[Decode]) -> String {
    let mut s = String::from("[");
    for (i, d) in ds.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        decode_to_json(d, &mut s);
    }
    s.push(']');
    s
}

/// Brings audio of any rate to 12 kHz (integer factors use a decimator).
pub fn to_12k(x: &[f32], rate: f32) -> Vec<f32> {
    let r = rate as f64;
    let f = (r / SAMPLE_RATE as f64).round();
    if f >= 1.0 && (r - f * SAMPLE_RATE as f64).abs() < 1e-6 {
        decimate(x, f as usize)
    } else {
        resample(x, r, SAMPLE_RATE as f64)
    }
}

/// Allocates `n` bytes (8-byte aligned) for the host to fill.
#[no_mangle]
pub extern "C" fn ft8_alloc(n: usize) -> *mut u8 {
    let words = n.div_ceil(8).max(1);
    let mut v: Vec<u64> = vec![0; words];
    let p = v.as_mut_ptr() as *mut u8;
    std::mem::forget(v);
    p
}

/// Frees a buffer from [`ft8_alloc`] (same `n`).
///
/// # Safety
/// `p` must come from `ft8_alloc(n)` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn ft8_free(p: *mut u8, n: usize) {
    if p.is_null() {
        return;
    }
    let words = n.div_ceil(8).max(1);
    drop(Vec::from_raw_parts(p as *mut u64, words, words));
}

/// New decoder: mode 0 = FT8, 1 = FT4. `passes` 0 keeps the default (3).
#[no_mangle]
pub extern "C" fn ft8_decoder_new(mode: u32) -> *mut Ft8Handle {
    let mode = if mode == 1 { Mode::Ft4 } else { Mode::Ft8 };
    Box::into_raw(Box::new(Ft8Handle {
        dec: Decoder::new(DecoderConfig::new(mode)),
        out: Vec::new(),
        pcm: Vec::new(),
        audio: Vec::new(),
        audio_rate: SAMPLE_RATE,
    }))
}

/// # Safety
/// `h` must come from [`ft8_decoder_new`] and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn ft8_decoder_free(h: *mut Ft8Handle) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

/// Settings: frequency range (Hz), number of passes, candidate limit and
/// OSD order; zero / negative values keep the current setting.
///
/// # Safety
/// `h` must be a live handle.
#[no_mangle]
pub unsafe extern "C" fn ft8_configure(
    h: *mut Ft8Handle,
    freq_min: f32,
    freq_max: f32,
    passes: i32,
    max_candidates: i32,
    osd_order: i32,
) {
    let h = &mut *h;
    let mut c = h.dec.config().clone();
    if freq_min > 0.0 {
        c.freq_min = freq_min;
    }
    if freq_max > 0.0 {
        c.freq_max = freq_max;
    }
    if passes > 0 {
        c.passes = passes as usize;
    }
    if max_candidates > 0 {
        c.max_candidates = max_candidates as usize;
    }
    if osd_order >= 0 {
        c.osd_order = osd_order as usize;
    }
    h.dec.set_config(c);
}

/// Adds a callsign (UTF-8, `len` bytes) to the hash table, e.g. your own.
///
/// # Safety
/// `h` live handle, `p` valid for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn ft8_add_call(h: *mut Ft8Handle, p: *const u8, len: usize) {
    let h = &mut *h;
    if let Ok(s) = std::str::from_utf8(std::slice::from_raw_parts(p, len)) {
        h.dec.hashes().insert(s);
    }
}

/// Decodes one slot: `n` f32 samples at `rate` Hz, `samples[0]` at the
/// slot boundary; `slot_time` is reported back. Returns the JSON array.
///
/// # Safety
/// `h` live handle, `samples` valid for `n` floats.
#[no_mangle]
pub unsafe extern "C" fn ft8_decode(
    h: *mut Ft8Handle,
    samples: *const f32,
    n: usize,
    rate: f32,
    slot_time: f64,
) -> *const u8 {
    let h = &mut *h;
    let x = std::slice::from_raw_parts(samples, n);
    let a = if (rate - SAMPLE_RATE).abs() < 0.5 {
        x.to_vec()
    } else {
        to_12k(x, rate)
    };
    let ds = h.dec.decode(&a, slot_time as i64);
    h.out = decodes_to_json(&ds).into_bytes();
    h.out.push(0);
    h.out.as_ptr()
}

/// Streaming input: appends `n` samples at `rate` Hz (the same rate for
/// the whole slot) to an internal buffer; [`ft8_decode_buffer`] resamples
/// it to 12 kHz in one go, decodes it and clears it. Returns the number of
/// buffered input samples.
///
/// # Safety
/// `h` live handle, `samples` valid for `n` floats.
#[no_mangle]
pub unsafe extern "C" fn ft8_push(
    h: *mut Ft8Handle,
    samples: *const f32,
    n: usize,
    rate: f32,
) -> usize {
    let h = &mut *h;
    if h.audio.is_empty() || (h.audio_rate - rate).abs() > 0.5 {
        h.audio.clear();
        h.audio_rate = rate;
    }
    h.audio
        .extend_from_slice(std::slice::from_raw_parts(samples, n));
    h.audio.len()
}

/// Decodes the pushed audio as one slot (its first sample at the slot
/// boundary) and clears the buffer. Returns the JSON array.
///
/// # Safety
/// `h` live handle.
#[no_mangle]
pub unsafe extern "C" fn ft8_decode_buffer(h: *mut Ft8Handle, slot_time: f64) -> *const u8 {
    let h = &mut *h;
    let raw = std::mem::take(&mut h.audio);
    let a = if (h.audio_rate - SAMPLE_RATE).abs() < 0.5 {
        raw
    } else {
        to_12k(&raw, h.audio_rate)
    };
    let ds = h.dec.decode(&a, slot_time as i64);
    h.out = decodes_to_json(&ds).into_bytes();
    h.out.push(0);
    h.out.as_ptr()
}

/// Mode of a decoder (0 FT8, 1 FT4), slot length in ms in the upper bits:
/// returns `slot_ms * 2 + mode`.
///
/// # Safety
/// `h` live handle.
#[no_mangle]
pub unsafe extern "C" fn ft8_mode(h: *const Ft8Handle) -> u32 {
    let m = (*h).dec.config().mode;
    (m.slot_time() * 1000.0) as u32 * 2 + (m == Mode::Ft4) as u32
}

/// Encodes `text` into 12 kHz audio (tone 0 at `f0`, peak 1.0), written
/// to an internal buffer; returns its pointer and stores the sample count
/// in `*n_out` (0 and an error JSON string pointer on failure).
///
/// # Safety
/// `h` live handle, `p` valid for `len` bytes, `n_out` writable.
#[no_mangle]
pub unsafe extern "C" fn ft8_encode(
    h: *mut Ft8Handle,
    p: *const u8,
    len: usize,
    f0: f32,
    n_out: *mut usize,
) -> *const f32 {
    let h = &mut *h;
    let mode = h.dec.config().mode;
    let text = std::str::from_utf8(std::slice::from_raw_parts(p, len)).unwrap_or("");
    let mut hashes = CallHashes::default();
    match crate::encode(mode, text, &mut hashes) {
        Ok((_, tones)) => {
            h.pcm = crate::wave::synthesize(mode, &tones, f0, 1.0);
            *n_out = h.pcm.len();
            h.pcm.as_ptr()
        }
        Err(e) => {
            let mut s = String::from("{\"error\":");
            json_str(&e.0, &mut s);
            s.push('}');
            h.out = s.into_bytes();
            h.out.push(0);
            *n_out = 0;
            h.out.as_ptr() as *const f32
        }
    }
}
