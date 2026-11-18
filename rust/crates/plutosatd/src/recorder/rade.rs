//! The recorder's RADE V1 mode (docs/rade.md "Recorder").
//!
//! In real time, [`RadeDetector`] runs RADE's modem front end
//! (plutosat-rade's [`FrontEnd`]: acquisition, sync, OFDM demodulation; no
//! neural network) on the channel's 8 kHz USB audio. While it is in sync it
//! stores each modem frame's latents (`rade.sym`, [`Record`]); when it gets
//! into sync it re-demodulates the frames that went by during acquisition
//! (up to the pre-roll) so the symbols start with the over. Frames whose
//! pilots fail (a fade, or the 3 s the receiver holds sync after a signal
//! has gone) are kept only if a good frame follows.
//!
//! Later, at low priority, [`decode`] runs the RADE decoder network and
//! FARGAN on the stored latents (`speech.wav`, 16 kHz) and applies rade_c's
//! unique-word check, which needs the network (more than 7 UW errors in a
//! second of sync: rade_c drops sync there; here the decoder starts again).
//! An over whose first second fails and that fails in most seconds was a
//! false sync and is rejected. [`redemodulate`] demodulates the stored audio
//! again, with frequency shifts for signals outside the +-50 Hz the
//! receiver pulls in.
//!
//! `rade.sym`: the header `PSRADE01`, then records of (u32 position of the
//! frame's pilot symbol in the over's audio, u16 payload length, payload):
//! u8 kind (0 frame, 1 EOO), u8 flags (1 pilots passed, 2 re-demodulated
//! at the start), u16 value count, f32 SNR dB, f32 frequency offset Hz,
//! then the values as IEEE half floats (240 latents / 180 EOO soft bits).
//! All little-endian: 496 bytes per 120 ms frame.

use super::gate::{Detector, Event};
use super::store::{f16_from_f32, f32_from_f16, WavWriter};
use plutosat_rade::native::{Decoder, Frame, FrontEnd, Step, FEAT_FRAME, NEOO, NFEAT, NMF, NZ, SPEECH_FRAME, SPEECH_FS};
use serde_json::{json, Value};
use std::path::Path;

pub const SYM_FILE: &str = "rade.sym";
pub const SYM_MAGIC: &[u8; 8] = b"PSRADE01";
/// Cyclic prefix: a frame's audio starts this far before its pilot position.
const NCP: u64 = 32;
/// EOO frame length, samples.
const NEOO_SAMPLES: u64 = 1152;
/// The front end keeps 3 s of input: the most it can re-demodulate.
const BACKFILL_MAX: usize = 24;
/// Analytic-signal FIR (frequency-shifted re-demodulation): taps, delay.
const HILBERT_TAPS: usize = 127;

/// One stored frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// Position of the pilot symbol in the over's audio (8 kHz samples).
    pub pos: u32,
    pub eoo: bool,
    pub pilots_ok: bool,
    pub backfilled: bool,
    pub snr_db: f32,
    pub freq_hz: f32,
    pub values: Vec<f32>,
}

/// The payload of a frame (the recorder adds the position).
pub fn frame_payload(f: &Frame, backfilled: bool) -> Vec<u8> {
    let (kind, vals): (u8, &[f32]) = match &f.eoo {
        Some(b) => (1, b),
        None => (0, &f.z),
    };
    let mut p = Vec::with_capacity(12 + 2 * vals.len());
    p.push(kind);
    p.push(f.pilots_ok as u8 | (backfilled as u8) << 1);
    p.extend_from_slice(&(vals.len() as u16).to_le_bytes());
    p.extend_from_slice(&f.snr_db.to_le_bytes());
    p.extend_from_slice(&f.freq_hz.to_le_bytes());
    for v in vals {
        p.extend_from_slice(&f16_from_f32(*v).to_le_bytes());
    }
    p
}

/// A data record as the recorder writes it.
pub fn record_bytes(pos_rel: u32, payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(6 + payload.len());
    b.extend_from_slice(&pos_rel.to_le_bytes());
    b.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    b.extend_from_slice(payload);
    b
}

/// Parse a `rade.sym` file.
pub fn parse_sym(b: &[u8]) -> Result<Vec<Record>, String> {
    if b.len() < 8 || &b[..8] != SYM_MAGIC {
        return Err("not a rade.sym file".into());
    }
    let mut v = Vec::new();
    let mut o = 8;
    while o + 6 <= b.len() {
        let pos = u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let len = u16::from_le_bytes([b[o + 4], b[o + 5]]) as usize;
        o += 6;
        if o + len > b.len() || len < 12 {
            break; // cut short
        }
        let p = &b[o..o + len];
        o += len;
        let n = u16::from_le_bytes([p[2], p[3]]) as usize;
        if 12 + 2 * n > len {
            return Err("bad record".into());
        }
        v.push(Record {
            pos,
            eoo: p[0] == 1,
            pilots_ok: p[1] & 1 != 0,
            backfilled: p[1] & 2 != 0,
            snr_db: f32::from_le_bytes(p[4..8].try_into().unwrap()),
            freq_hz: f32::from_le_bytes(p[8..12].try_into().unwrap()),
            values: p[12..12 + 2 * n].chunks_exact(2).map(|c| f32_from_f16(u16::from_le_bytes([c[0], c[1]]))).collect(),
        });
    }
    Ok(v)
}

/// The analytic signal of real audio, shifted by `shift_hz` (delay
/// HILBERT_TAPS / 2 samples).
struct Shifter {
    h: Vec<f32>,
    hist: Vec<f32>,
    w: f64,
    ph: f64,
}

impl Shifter {
    fn new(shift_hz: f64) -> Shifter {
        let c = (HILBERT_TAPS - 1) / 2;
        let h = (0..HILBERT_TAPS)
            .map(|k| {
                let t = k as f64 - c as f64;
                if (k as i64 - c as i64) % 2 == 0 {
                    0.0
                } else {
                    (2.0 / (std::f64::consts::PI * t) * (0.54 - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (HILBERT_TAPS - 1) as f64).cos())) as f32
                }
            })
            .collect();
        Shifter { h, hist: vec![0.0; HILBERT_TAPS], w: 2.0 * std::f64::consts::PI * shift_hz / 8000.0, ph: 0.0 }
    }

    fn process(&mut self, x: &[f32], out: &mut Vec<[f32; 2]>) {
        let c = (HILBERT_TAPS - 1) / 2;
        for &v in x {
            self.hist.rotate_left(1);
            self.hist[HILBERT_TAPS - 1] = v;
            let mut q = 0f32;
            for k in (1..HILBERT_TAPS).step_by(2) {
                q += self.h[k] * self.hist[HILBERT_TAPS - 1 - k];
            }
            let i = self.hist[HILBERT_TAPS - 1 - c];
            let (s, co) = self.ph.sin_cos();
            out.push([(i as f64 * co - q as f64 * s) as f32, (i as f64 * s + q as f64 * co) as f32]);
            self.ph = (self.ph + self.w) % (2.0 * std::f64::consts::PI);
        }
    }
}

/// The RADE gate: the front end's sync (see the module doc).
pub struct RadeDetector {
    fe: FrontEnd,
    backfill: usize,
    shifter: Option<Shifter>,
    /// Position offset of the front end's input against the stream (the
    /// shifter's delay).
    delay: u64,
    steps: Vec<Step>,
    xf: Vec<f32>,
    xa: Vec<[f32; 2]>,
    /// In an over: waiting for its first frame (after the sync step).
    first: bool,
    in_over: bool,
    /// Frames with failed pilots held until a good one follows.
    held: Vec<Frame>,
    last_end: u64,
    // per over
    frames: u64,
    backfilled: u64,
    held_kept: u64,
    snr: Vec<f32>,
    freq_first: Option<f32>,
    freq_last: f32,
    eoo: Option<Vec<f32>>,
    syncs: u32,
    // status
    state_sync: bool,
    snr_now: f32,
    freq_now: f32,
}

impl RadeDetector {
    /// `pre_roll_s`: how far back frames are re-demodulated at the start of
    /// an over (at most 2.88 s); `shift_hz`: shift the audio first (0: as
    /// the real-time receiver, the real audio).
    pub fn new(pre_roll_s: f64, shift_hz: f64) -> RadeDetector {
        RadeDetector {
            fe: FrontEnd::new(),
            backfill: ((pre_roll_s / 0.12).floor() as usize).min(BACKFILL_MAX),
            shifter: (shift_hz != 0.0).then(|| Shifter::new(shift_hz)),
            delay: if shift_hz != 0.0 { (HILBERT_TAPS as u64 - 1) / 2 } else { 0 },
            steps: Vec::new(),
            xf: Vec::new(),
            xa: Vec::new(),
            first: false,
            in_over: false,
            held: Vec::new(),
            last_end: 0,
            frames: 0,
            backfilled: 0,
            held_kept: 0,
            snr: Vec::new(),
            freq_first: None,
            freq_last: 0.0,
            eoo: None,
            syncs: 0,
            state_sync: false,
            snr_now: 0.0,
            freq_now: 0.0,
        }
    }

    fn p(&self, fe_pos: i64) -> u64 {
        (fe_pos.max(0) as u64).saturating_sub(self.delay)
    }

    fn emit(&mut self, f: &Frame, backfilled: bool, ev: &mut Vec<Event>) {
        let pos = self.p(f.pos);
        ev.push(Event::Data { pos, payload: frame_payload(f, backfilled) });
        if f.eoo.is_some() {
            self.eoo = f.eoo.clone();
            return;
        }
        self.frames += 1;
        self.backfilled += backfilled as u64;
        self.snr.push(f.snr_db);
        self.freq_first.get_or_insert(f.freq_hz);
        self.freq_last = f.freq_hz;
    }

    fn step(&mut self, s: Step, ev: &mut Vec<Event>) {
        self.state_sync = s.state_sync;
        self.snr_now = s.snr_db;
        self.freq_now = s.freq_hz;
        if s.synced {
            self.first = true;
            self.syncs += 1;
        }
        if let Some(f) = s.frame {
            if self.first {
                self.first = false;
                let floor = self.last_end as i64 + self.delay as i64;
                let bf = self.fe.backfill(f.pos, floor, self.backfill);
                let start = bf.first().map_or(f.pos, |b| b.pos);
                if !self.in_over {
                    self.in_over = true;
                    ev.push(Event::Start(self.p(start).saturating_sub(NCP)));
                }
                for b in &bf {
                    self.emit(b, true, ev);
                }
            }
            if !self.in_over {
                return;
            }
            if f.eoo.is_some() {
                self.held.clear();
                self.emit(&f, false, ev);
                self.last_end = self.p(f.pos) + NEOO_SAMPLES;
                self.in_over = false;
                ev.push(Event::End(self.last_end));
            } else if f.pilots_ok {
                let held = std::mem::take(&mut self.held);
                self.held_kept += held.len() as u64;
                for h in &held {
                    self.emit(h, false, ev);
                }
                self.emit(&f, false, ev);
                self.last_end = self.p(f.pos) + NMF as u64;
            } else {
                self.held.push(f);
            }
        }
        if s.lost && self.in_over {
            self.held.clear();
            self.in_over = false;
            ev.push(Event::End(self.last_end));
        }
    }

    /// Flush at the end of a stream (offline): an over still open ends at
    /// its last good frame.
    pub fn finish(&mut self, ev: &mut Vec<Event>) {
        if self.in_over {
            self.held.clear();
            self.in_over = false;
            ev.push(Event::End(self.last_end));
        }
    }
}

impl Detector for RadeDetector {
    fn audio(&mut self, _pos: u64, x: &[i16], ev: &mut Vec<Event>) {
        self.xf.clear();
        self.xf.extend(x.iter().map(|&v| v as f32 / 32768.0));
        let mut steps = std::mem::take(&mut self.steps);
        steps.clear();
        if let Some(sh) = self.shifter.as_mut() {
            self.xa.clear();
            sh.process(&self.xf, &mut self.xa);
            self.fe.push_analytic(&self.xa, &mut steps);
        } else {
            self.fe.push_real(&self.xf, &mut steps);
        }
        for s in steps.drain(..) {
            self.step(s, ev);
        }
        self.steps = steps;
    }

    fn reset(&mut self) {
        self.fe.reset();
        self.held.clear();
        self.first = false;
        self.in_over = false;
        self.last_end = 0;
        self.state_sync = false;
    }

    fn status(&self) -> Value {
        json!({"sync": self.state_sync, "snr_db": (self.snr_now * 10.0).round() / 10.0, "freq_offset_hz": (self.freq_now * 10.0).round() / 10.0})
    }

    fn signal_s(&self) -> f64 {
        self.frames as f64 * 0.12
    }

    fn take_summary(&mut self) -> Value {
        let n = self.snr.len().max(1) as f32;
        let mut s = self.snr.clone();
        s.sort_by(f32::total_cmp);
        let r = |x: f32| (x * 10.0).round() / 10.0;
        let v = json!({
            "frames": self.frames,
            "frames_backfilled": self.backfilled,
            "frames_held": self.held_kept,
            "syncs": self.syncs,
            "snr_db": if s.is_empty() { Value::Null } else { json!({"min": r(s[0]), "median": r(s[s.len() / 2]), "max": r(s[s.len() - 1]), "mean": r(s.iter().sum::<f32>() / n)}) },
            "freq_offset_hz": self.freq_first.map(|f| json!({"first": r(f), "last": r(self.freq_last)})),
            "eoo": self.eoo.is_some(),
            "eoo_bits": self.eoo.as_ref().map(|b| b.iter().map(|&x| if x >= 0.0 { '1' } else { '0' }).collect::<String>()),
            "eoo_quality": self.eoo.as_ref().map(|b| r(b.iter().map(|x| x.abs()).sum::<f32>() / NEOO as f32 * 10.0) / 10.0),
        });
        self.frames = 0;
        self.backfilled = 0;
        self.held_kept = 0;
        self.snr.clear();
        self.freq_first = None;
        self.eoo = None;
        self.syncs = 0;
        v
    }

    fn data_file(&self) -> Option<(&'static str, Vec<u8>)> {
        Some((SYM_FILE, SYM_MAGIC.to_vec()))
    }

    fn split(&mut self, at: u64) {
        // the next over starts here: no re-demodulation into the last one
        self.last_end = self.last_end.max(at);
    }
}

// ------------------------------------------------------------------ batch decoding

/// What [`decode`] did.
#[derive(Debug, Clone, Default)]
pub struct DecodeResult {
    pub frames: usize,
    pub segments: usize,
    pub speech_s: f64,
    /// Seconds of sync whose UW check failed, and of them in the first one.
    pub uw_fail_s: usize,
    pub uw_seconds: usize,
    pub first_second_failed: bool,
    /// A false sync: reject the over.
    pub rejected: bool,
    pub features: Vec<f32>,
}

/// Runs of consecutive frames (the decoder starts again at each).
pub fn segments(recs: &[Record]) -> Vec<Vec<&Record>> {
    let mut out: Vec<Vec<&Record>> = Vec::new();
    let mut last: Option<u32> = None;
    for r in recs.iter().filter(|r| !r.eoo && r.values.len() == NZ) {
        let cont = last.is_some_and(|l| {
            let d = r.pos as i64 - l as i64;
            (NMF as i64 - 200..=NMF as i64 + 200).contains(&d)
        });
        if !cont {
            out.push(Vec::new());
        }
        out.last_mut().unwrap().push(r);
        last = Some(r.pos);
    }
    out
}

/// Decode stored frames into 16 kHz speech (written to `speech`, aligned to
/// the over's audio: frame position x 2) with rade_c's UW rule.
pub fn decode(recs: &[Record], speech: Option<&Path>, keep_features: bool) -> std::io::Result<DecodeResult> {
    let mut dec = Decoder::new();
    let mut r = DecodeResult::default();
    let mut w = match speech {
        Some(p) => Some(WavWriter::create(p, SPEECH_FS)?),
        None => None,
    };
    let mut written: u64 = 0;
    let mut feat = vec![0f32; NFEAT];
    let mut pcm = vec![0f32; SPEECH_FRAME];
    let mut out: Vec<i16> = Vec::new();
    for seg in segments(recs) {
        r.segments += 1;
        dec.reset();
        out.clear();
        let (mut count, mut uw) = (0usize, 0u32);
        for f in &seg {
            uw += dec.frame(&f.values, &mut feat);
            count += 1;
            r.frames += 1;
            // rade_c: once per second of sync (8 frames), more than 7 UW errors fail
            if count % 8 == 0 {
                r.uw_seconds += 1;
                if uw > 7 {
                    r.uw_fail_s += 1;
                    if count == 8 && r.segments == 1 {
                        r.first_second_failed = true;
                    }
                    dec.reset();
                }
                uw = 0;
            }
            if keep_features {
                r.features.extend_from_slice(&feat);
            }
            for fr in feat.chunks_exact(FEAT_FRAME) {
                if dec.synth(fr, &mut pcm) {
                    out.extend(pcm.iter().map(|&v| (v * 32768.0).round().clamp(-32767.0, 32767.0) as i16));
                }
            }
        }
        if let Some(w) = w.as_mut() {
            let at = 2 * seg[0].pos as u64;
            if at > written {
                w.write(&vec![0; (at - written) as usize])?;
                written = at;
            }
            w.write(&out)?;
            written += out.len() as u64;
        }
        r.speech_s += out.len() as f64 / SPEECH_FS as f64;
    }
    if let Some(w) = w {
        w.finish(SPEECH_FS)?;
    }
    r.rejected = r.first_second_failed && 2 * r.uw_fail_s > r.uw_seconds;
    Ok(r)
}

/// Demodulate an over's audio again (offline): for each shift in
/// `shifts_hz`, the front end over the whole audio with re-demodulation at
/// every sync; the shift with the most good frames wins. Returns its
/// records, the shift, and its detector summary.
pub fn redemodulate(audio: &[i16], shifts_hz: &[f64]) -> (Vec<Record>, f64, Value) {
    let mut best: Option<(usize, Vec<Record>, f64, Value)> = None;
    for &sh in shifts_hz {
        let mut d = RadeDetector::new(2.88, sh);
        let mut ev = Vec::new();
        for (k, c) in audio.chunks(960).enumerate() {
            d.audio((k * 960) as u64, c, &mut ev);
        }
        // the receiver needs the following frame to finish the last
        d.audio(audio.len() as u64, &[0; 2 * NMF], &mut ev);
        d.finish(&mut ev);
        let recs: Vec<Record> = ev
            .iter()
            .filter_map(|e| match e {
                Event::Data { pos, payload } => {
                    let b = record_bytes(*pos as u32, payload);
                    let mut file = SYM_MAGIC.to_vec();
                    file.extend_from_slice(&b);
                    parse_sym(&file).ok().and_then(|mut v| v.pop())
                }
                _ => None,
            })
            .collect();
        let good = recs.iter().filter(|r| r.pilots_ok && !r.eoo).count();
        let summary = d.take_summary();
        if best.as_ref().is_none_or(|b| good > b.0) {
            best = Some((good, recs, sh, summary));
        }
    }
    let (_, recs, sh, s) = best.unwrap_or((0, Vec::new(), 0.0, Value::Null));
    (recs, sh, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        let f = Frame { pos: 1234, pilots_ok: true, snr_db: 7.5, freq_hz: -3.25, z: (0..NZ).map(|k| k as f32 * 0.01 - 1.0).collect(), eoo: None };
        let mut file = SYM_MAGIC.to_vec();
        file.extend(record_bytes(500, &frame_payload(&f, true)));
        let e = Frame { eoo: Some(vec![1.0; NEOO]), z: Vec::new(), pilots_ok: false, ..f.clone() };
        file.extend(record_bytes(1460, &frame_payload(&e, false)));
        assert_eq!(file.len(), 8 + 6 + 12 + 480 + 6 + 12 + 360);
        let v = parse_sym(&file).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].pos, v[0].eoo, v[0].pilots_ok, v[0].backfilled, v[0].snr_db, v[0].freq_hz), (500, false, true, true, 7.5, -3.25));
        assert!(v[0].values.iter().zip(&f.z).all(|(a, b)| (a - b).abs() < 1e-3));
        assert!(v[1].eoo && v[1].values.len() == NEOO && !v[1].pilots_ok);
        // a record cut short at the end is dropped
        assert_eq!(parse_sym(&file[..file.len() - 3]).unwrap().len(), 1);
    }
}
