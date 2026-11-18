//! The recorder's store: one directory per over under the configured
//! directory, named `<UTC start>-<recorder>` (`20261118T120102.345Z-rade`):
//!
//! | file | what |
//! |---|---|
//! | `meta.json` | [`OverMeta`]: written at the start (state "recording"), at the end and after post-processing |
//! | `audio.wav` | the channel's audio, 8 kHz 16-bit mono, pre-roll and post-roll included |
//! | `rade.sym` | RADE: the demodulated latent frames ([`crate::recorder::rade`]) |
//! | `speech.wav` | RADE: the decoded speech, 16 kHz 16-bit mono |
//!
//! The index is the list of `meta.json` files, read at start; overs left
//! in state "recording" (the daemon stopped) are closed then. Retention:
//! the oldest closed overs go first when the total exceeds the limit, and
//! every over older than the age limit.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Sample rate of the recorded audio.
pub const AUDIO_RATE: u32 = 8000;

/// What post-processing has done with an over.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PostState {
    /// "none" (the mode has none), "pending", "running", "done", "failed".
    pub state: String,
    pub error: Option<String>,
    /// CPU time it took, s, and that over the over's signal time.
    pub cpu_s: Option<f64>,
    pub rtf: Option<f64>,
    /// When it finished, UTC s.
    pub at: Option<f64>,
    /// Mode-specific results (RADE: speech_s, uw_fail_s, segments, ...).
    pub info: Value,
}

/// An over's metadata (`meta.json`, the API's over object).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverMeta {
    pub id: String,
    /// The recorder channel's id and mode.
    pub recorder: String,
    pub mode: String,
    /// "recording" or "done".
    pub state: String,
    /// UTC of the first audio sample (pre-roll included), s.
    pub start: f64,
    /// UTC when the signal was detected (start of the gate / first RADE frame), s.
    pub signal_start: f64,
    /// Audio length, s.
    pub duration_s: f64,
    /// Time with signal (gate open / RADE frames), s.
    pub signal_s: f64,
    /// Dial frequency, IF Hz, and on the downlink.
    pub freq_hz: f64,
    pub downlink_hz: f64,
    pub audio_rate: u32,
    /// Bytes on disk (all files).
    pub bytes: u64,
    /// Mode-specific: RADE: frames, snr_db, freq_offset_hz, eoo, ...;
    /// power gate: level_dbfs, floor_dbfs.
    pub info: Value,
    pub post: PostState,
}

/// A 16-bit mono WAV written as it comes; the header's sizes are set on
/// [`WavWriter::finish`] (and by [`fix_wav`] after a crash).
pub struct WavWriter {
    w: BufWriter<File>,
    n: u64,
}

pub fn wav_header(rate: u32, samples: u64) -> [u8; 44] {
    let d = (samples * 2).min(u32::MAX as u64 - 36) as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + d).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&d.to_le_bytes());
    h
}

impl WavWriter {
    pub fn create(path: &Path, rate: u32) -> std::io::Result<WavWriter> {
        let mut w = BufWriter::with_capacity(64 * 1024, File::create(path)?);
        w.write_all(&wav_header(rate, 0))?;
        Ok(WavWriter { w, n: 0 })
    }

    pub fn write(&mut self, x: &[i16]) -> std::io::Result<()> {
        let mut b = Vec::with_capacity(x.len() * 2);
        for v in x {
            b.extend_from_slice(&v.to_le_bytes());
        }
        self.n += x.len() as u64;
        self.w.write_all(&b)
    }

    pub fn samples(&self) -> u64 {
        self.n
    }

    /// Set the sizes and close; returns the samples written.
    pub fn finish(self, rate: u32) -> std::io::Result<u64> {
        let n = self.n;
        self.finish_at(rate, n)
    }

    /// Cut the audio to its first `n` samples (at most), set the sizes and
    /// close; returns the samples kept.
    pub fn finish_at(mut self, rate: u32, n: u64) -> std::io::Result<u64> {
        self.w.flush()?;
        let n = n.min(self.n);
        let mut f = self.w.into_inner().map_err(|e| e.into_error())?;
        f.set_len(44 + 2 * n)?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&wav_header(rate, n))?;
        Ok(n)
    }
}

/// Set a WAV's header sizes from its file length (an over cut short).
pub fn fix_wav(path: &Path, rate: u32) -> std::io::Result<u64> {
    let len = fs::metadata(path)?.len();
    let n = len.saturating_sub(44) / 2;
    let mut f = fs::OpenOptions::new().write(true).open(path)?;
    f.write_all(&wav_header(rate, n))?;
    Ok(n)
}

/// Read a 16-bit mono WAV (the files written here).
pub fn read_wav(path: &Path) -> std::io::Result<(u32, Vec<i16>)> {
    let b = fs::read(path)?;
    if b.len() < 44 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(std::io::Error::other("not a WAV file"));
    }
    let rate = u32::from_le_bytes([b[24], b[25], b[26], b[27]]);
    Ok((rate, b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()))
}

/// The store directory name of an over starting at `utc` (s) on `recorder`.
pub fn over_id(utc: f64, recorder: &str) -> String {
    let ms = (utc * 1000.0).round() as i64;
    let (secs, msr) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}.{msr:03}Z-{recorder}", sod / 3600, sod / 60 % 60, sod % 60)
}

/// Days since 1970-01-01 -> (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// An over id is a single path component of the expected form.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !id.starts_with('.')
}

/// The store: the directory and the index of its overs (oldest first).
pub struct Store {
    pub dir: PathBuf,
    overs: Vec<OverMeta>,
}

fn dir_bytes(p: &Path) -> u64 {
    fs::read_dir(p).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()).unwrap_or(0)
}

impl Store {
    /// Open (create) the directory and read the index; overs still in
    /// state "recording" are closed. Returns the store and the ids of
    /// overs whose post-processing is pending or was interrupted.
    pub fn open(dir: &Path) -> std::io::Result<Store> {
        fs::create_dir_all(dir)?;
        let mut overs = Vec::new();
        for e in fs::read_dir(dir)?.flatten() {
            let p = e.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()).map(String::from) else { continue };
            if !p.is_dir() || !valid_id(&name) {
                continue;
            }
            let Ok(s) = fs::read_to_string(p.join("meta.json")) else { continue };
            let Ok(mut m) = serde_json::from_str::<OverMeta>(&s) else {
                tracing::warn!("recorder: {}: unreadable meta.json", p.display());
                continue;
            };
            m.id = name;
            let mut dirty = false;
            if m.state == "recording" {
                if let Ok(n) = fix_wav(&p.join("audio.wav"), m.audio_rate.max(1)) {
                    m.duration_s = n as f64 / m.audio_rate.max(1) as f64;
                }
                m.state = "done".into();
                dirty = true;
            }
            if m.post.state == "running" {
                m.post.state = "pending".into();
                dirty = true;
            }
            let b = dir_bytes(&p);
            if b != m.bytes {
                m.bytes = b;
                dirty = true;
            }
            if dirty {
                let _ = write_meta(&p, &m);
            }
            overs.push(m);
        }
        overs.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        Ok(Store { dir: dir.to_path_buf(), overs })
    }

    pub fn path(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    pub fn list(&self) -> &[OverMeta] {
        &self.overs
    }

    pub fn get(&self, id: &str) -> Option<&OverMeta> {
        self.overs.iter().find(|o| o.id == id)
    }

    pub fn total_bytes(&self) -> u64 {
        self.overs.iter().map(|o| o.bytes).sum()
    }

    /// Create an over's directory and its meta.json (a unique id is made
    /// from m.start / m.recorder).
    pub fn create(&mut self, m: &mut OverMeta) -> std::io::Result<PathBuf> {
        let base = over_id(m.start, &m.recorder);
        let mut id = base.clone();
        let mut k = 1;
        while self.dir.join(&id).exists() {
            id = format!("{base}{k}");
            k += 1;
        }
        m.id = id.clone();
        let p = self.dir.join(&id);
        fs::create_dir_all(&p)?;
        write_meta(&p, m)?;
        self.overs.push(m.clone());
        Ok(p)
    }

    /// Save an over's meta (and its size) to disk and the index.
    pub fn update(&mut self, m: &OverMeta) -> std::io::Result<OverMeta> {
        let p = self.dir.join(&m.id);
        let mut m = m.clone();
        write_meta(&p, &m)?;
        m.bytes = dir_bytes(&p);
        write_meta(&p, &m)?;
        if let Some(o) = self.overs.iter_mut().find(|o| o.id == m.id) {
            *o = m.clone();
        } else {
            self.overs.push(m.clone());
        }
        Ok(m)
    }

    pub fn delete(&mut self, id: &str) -> std::io::Result<bool> {
        let Some(k) = self.overs.iter().position(|o| o.id == id) else { return Ok(false) };
        if !valid_id(id) {
            return Ok(false);
        }
        fs::remove_dir_all(self.dir.join(id))?;
        self.overs.remove(k);
        Ok(true)
    }

    /// Delete closed overs older than `max_age_s` (0: none) and then the
    /// oldest closed ones while the total exceeds `max_bytes`. Returns the
    /// ids deleted.
    pub fn enforce(&mut self, max_bytes: u64, max_age_s: f64, now: f64) -> Vec<String> {
        let mut gone = Vec::new();
        let closed = |o: &OverMeta| o.state != "recording" && o.post.state != "running";
        if max_age_s > 0.0 {
            let old: Vec<String> = self.overs.iter().filter(|o| closed(o) && o.start < now - max_age_s).map(|o| o.id.clone()).collect();
            for id in old {
                if self.delete(&id).unwrap_or(false) {
                    gone.push(id);
                }
            }
        }
        while self.total_bytes() > max_bytes {
            let Some(id) = self.overs.iter().find(|o| closed(o)).map(|o| o.id.clone()) else { break };
            match self.delete(&id) {
                Ok(true) => gone.push(id),
                _ => break,
            }
        }
        gone
    }
}

pub fn write_meta(dir: &Path, m: &OverMeta) -> std::io::Result<()> {
    let tmp = dir.join("meta.json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(m).map_err(std::io::Error::other)?)?;
    fs::rename(tmp, dir.join("meta.json"))
}

// ------------------------------------------------------------------ half floats

/// f32 -> IEEE half (round to nearest even; overflow to infinity).
pub fn f16_from_f32(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xFF) as i32;
    let man = b & 0x7F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1F {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rem = m & ((1 << shift) - 1);
        let mid = 1 << (shift - 1);
        let r = if rem > mid || (rem == mid && half & 1 == 1) { half + 1 } else { half };
        return sign | r as u16;
    }
    let half = ((e as u32) << 10) | (man >> 13);
    let rem = man & 0x1FFF;
    let r = if rem > 0x1000 || (rem == 0x1000 && half & 1 == 1) { half + 1 } else { half };
    sign | r as u16
}

pub fn f32_from_f16(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1F) as u32;
    let man = (h & 0x3FF) as u32;
    let bits = if exp == 0 {
        if man == 0 {
            sign
        } else {
            // subnormal
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3FF) << 13)
        }
    } else if exp == 0x1F {
        sign | 0x7F80_0000 | (man << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (man << 13)
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("plutosatd-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn over(s: &mut Store, start: f64, kb: usize) -> String {
        let mut m = OverMeta { recorder: "r".into(), mode: "usb".into(), state: "recording".into(), start, audio_rate: AUDIO_RATE, ..Default::default() };
        let p = s.create(&mut m).unwrap();
        let mut w = WavWriter::create(&p.join("audio.wav"), AUDIO_RATE).unwrap();
        w.write(&vec![7i16; kb * 512]).unwrap();
        let n = w.finish(AUDIO_RATE).unwrap();
        m.state = "done".into();
        m.duration_s = n as f64 / AUDIO_RATE as f64;
        s.update(&m).unwrap();
        m.id
    }

    #[test]
    fn ids_are_utc() {
        assert_eq!(over_id(1_763_467_262.3456, "rade"), "20251118T120102.346Z-rade");
        assert_eq!(over_id(0.0, "x"), "19700101T000000.000Z-x");
        assert!(valid_id("20251118T120102.346Z-rade"));
        assert!(!valid_id("../etc"));
        assert!(!valid_id("a/b"));
    }

    #[test]
    fn half_floats_round_trip() {
        for &x in &[0.0f32, 1.0, -1.5, 3.14159, 1e-3, -2.5e-5, 65504.0, 1e-7] {
            let y = f32_from_f16(f16_from_f32(x));
            assert!((x - y).abs() <= x.abs() * 1e-3 + 6e-8, "{x} -> {y}");
        }
        assert_eq!(f16_from_f32(1.0), 0x3C00);
        assert_eq!(f16_from_f32(1e6), 0x7C00);
        assert_eq!(f16_from_f32(-2.0), 0xC000);
        // round to nearest even: 1 + 2^-11 is halfway between 1 and 1 + 2^-10
        assert_eq!(f16_from_f32(1.0 + 1.0 / 2048.0), 0x3C00);
        assert_eq!(f16_from_f32(1.0 + 3.0 / 2048.0), 0x3C02);
    }

    #[test]
    fn index_reopen_and_crash_recovery() {
        let d = tmpdir("index");
        let mut s = Store::open(&d).unwrap();
        let a = over(&mut s, 1000.0, 10);
        let b = over(&mut s, 2000.0, 20);
        // an over cut short: state recording, header sizes unset
        let mut m = OverMeta { recorder: "r".into(), mode: "rade".into(), state: "recording".into(), start: 3000.0, audio_rate: AUDIO_RATE, ..Default::default() };
        m.post.state = "running".into();
        let p = s.create(&mut m).unwrap();
        let mut w = WavWriter::create(&p.join("audio.wav"), AUDIO_RATE).unwrap();
        w.write(&[1; 8000]).unwrap();
        drop(w); // flushed by BufWriter's drop, header not fixed
        let s2 = Store::open(&d).unwrap();
        let ids: Vec<&str> = s2.list().iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [a.as_str(), b.as_str(), m.id.as_str()]);
        let c = s2.get(&m.id).unwrap();
        assert_eq!(c.state, "done");
        assert_eq!(c.post.state, "pending");
        assert!((c.duration_s - 1.0).abs() < 1e-9);
        let (rate, x) = read_wav(&p.join("audio.wav")).unwrap();
        assert_eq!((rate, x.len()), (AUDIO_RATE, 8000));
        assert!(s2.get(&b).unwrap().bytes > 20 * 1024);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn retention_deletes_oldest_first_and_old_ones() {
        let d = tmpdir("retention");
        let mut s = Store::open(&d).unwrap();
        let ids: Vec<String> = (0..5).map(|k| over(&mut s, 1000.0 + k as f64 * 100.0, 100)).collect();
        let total = s.total_bytes();
        assert!(total > 5 * 100 * 1024);
        // a limit for about three overs: the two oldest go
        let gone = s.enforce(total * 3 / 5 + 1000, 0.0, 2000.0);
        assert_eq!(gone, ids[..2]);
        assert!(!d.join(&ids[0]).exists() && d.join(&ids[2]).exists());
        // age limit 250 s at t = 1600: start < 1350 goes (1200, 1300)
        let gone = s.enforce(u64::MAX, 250.0, 1600.0);
        assert_eq!(gone, ids[2..4]);
        assert_eq!(s.list().len(), 1);
        // an over being recorded is never deleted
        let mut m = OverMeta { recorder: "r".into(), state: "recording".into(), start: 1.0, ..Default::default() };
        s.create(&mut m).unwrap();
        let gone = s.enforce(0, 10.0, 1e9);
        assert_eq!(gone, [ids[4].clone()]);
        assert_eq!(s.list().len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }
}
