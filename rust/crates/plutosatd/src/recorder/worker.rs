//! One recorder channel in real time (thread "rec-<id>"): the narrowband
//! thread's audio blocks and level readings ([`Msg`]) -> 8 kHz ->
//! the mode's [`Detector`] -> overs in the store, with pre- and post-roll.
//!
//! Stream positions count 8 kHz samples since the channel's audio started
//! (lost audio is filled with silence, so positions stay in step with
//! time). The last seconds of audio are kept in a ring: an over starts
//! `pre_roll_s` before the detector's start (not before the end of the
//! previous over) and ends `post_roll_s` after its end; the audio is
//! written as it comes and the file is cut back to that end when the over
//! closes (detectors report the end late: the power gate after its hang
//! time, RADE after it lost sync).

use super::gate::{Detector, Event, PowerGate};
use super::resample::Resampler12k8k;
use super::store::{OverMeta, WavWriter, AUDIO_RATE};
use super::{Job, RecShared};
use crate::config::RecChannelCfg;
use crate::ft8d::AudioClock;
use crate::util::round;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the narrowband thread sends a recorder.
#[derive(Debug, Clone)]
pub enum Msg {
    /// 12 kHz audio: the session it came from, the counter of its first
    /// sample, when the ring data was read (Unix µs), the demodulator delay.
    Audio { src: u32, counter: u64, samples: Vec<i16>, read_us: i64, delay_us: i64 },
    /// A level reading: passband level before the AGC, dBFS, at audio counter `counter`.
    Meter { src: u32, counter: u64, level_dbfs: f32 },
}

/// Ring of recent audio, s.
const RING_S: u64 = 7;
/// A gap in the audio longer than this starts the stream again, 12 kHz samples.
const MAX_GAP: u64 = 5 * 12_000;

/// The detector of a mode.
pub fn detector(c: &RecChannelCfg) -> Result<Box<dyn Detector>, String> {
    match c.mode.as_str() {
        #[cfg(feature = "rade")]
        "rade" if super::rade_available() => Ok(Box::new(super::rade::RadeDetector::new(c.pre_roll_s, 0.0))),
        "rade" => Err(super::RADE_UNAVAILABLE.into()),
        _ => Ok(Box::new(PowerGate::new(c.open_db, c.close_db, c.hang()))),
    }
}

struct Cur {
    meta: OverMeta,
    dir: PathBuf,
    wav: WavWriter,
    data: Option<BufWriter<File>>,
    /// Stream position of the over's first audio sample.
    start: u64,
    /// Written up to this stream position.
    written: u64,
    active: bool,
    /// Close at this stream position (the end + post-roll).
    end_at: Option<u64>,
}

/// The real-time part of one recorder channel.
pub struct Worker {
    pub cfg: RecChannelCfg,
    sh: Arc<RecShared>,
    det: Box<dyn Detector>,
    rs: Resampler12k8k,
    clock: AudioClock,
    src: Option<u32>,
    /// 12 kHz counter of stream position 0, and the next one expected.
    c0: u64,
    next12: u64,
    /// Stream position of the next 8 kHz sample.
    pos: u64,
    ring: VecDeque<i16>,
    ring_start: u64,
    x8: Vec<i16>,
    ev: Vec<Event>,
    cur: Option<Cur>,
    last_close: u64,
    pub overs: u64,
    pub discarded: u64,
    /// Set while an over is open (RecLink::recording).
    busy: Arc<AtomicBool>,
}

impl Worker {
    pub fn new(cfg: RecChannelCfg, sh: Arc<RecShared>, busy: Arc<AtomicBool>) -> Result<Worker, String> {
        Ok(Worker {
            det: detector(&cfg)?,
            cfg,
            sh,
            rs: Resampler12k8k::new(),
            clock: AudioClock::default(),
            src: None,
            c0: 0,
            next12: 0,
            pos: 0,
            ring: VecDeque::new(),
            ring_start: 0,
            x8: Vec::new(),
            ev: Vec::new(),
            cur: None,
            last_close: 0,
            overs: 0,
            discarded: 0,
            busy,
        })
    }

    /// Live status for `GET /api/recorder`.
    pub fn status(&self) -> Value {
        let mut v = self.det.status();
        v["recording"] = json!(self.cur.as_ref().map(|c| json!({"id": c.meta.id, "duration_s": round((self.pos - c.start) as f64 / AUDIO_RATE as f64, 1),
                                                                     "signal": c.active, "signal_s": round(self.det.signal_s(), 1)})));
        v["overs"] = json!(self.overs);
        v["discarded"] = json!(self.discarded);
        v
    }

    fn utc(&self, pos: u64) -> f64 {
        let c = self.c0 + pos * 3 / 2;
        self.clock.utc_us(c).map(|u| u as f64 / 1e6).unwrap_or_else(crate::util::unix_time)
    }

    /// Start again: another session, a long gap.
    fn restart(&mut self) {
        self.close(self.pos);
        self.det.reset();
        self.rs = Resampler12k8k::new();
        self.clock.reset();
        self.pos = 0;
        self.ring.clear();
        self.ring_start = 0;
        self.last_close = 0;
    }

    pub fn handle(&mut self, m: Msg) {
        match m {
            Msg::Audio { src, counter, samples, read_us, delay_us } => {
                if self.src != Some(src) || counter + 12_000 < self.next12 || counter > self.next12 + MAX_GAP {
                    self.restart();
                    self.src = Some(src);
                    self.c0 = counter;
                    self.next12 = counter;
                }
                if counter > self.next12 {
                    // lost audio: silence keeps the positions in step
                    let gap = vec![0i16; (counter - self.next12) as usize];
                    self.next12 = counter;
                    self.feed(&gap);
                }
                let skip = (self.next12 - counter).min(samples.len() as u64) as usize;
                self.clock.add(counter, samples.len(), read_us, delay_us);
                self.feed(&samples[skip..]);
            }
            Msg::Meter { src, counter, level_dbfs } => {
                if self.src != Some(src) || counter < self.c0 {
                    return;
                }
                let pos = (counter - self.c0) * 2 / 3;
                let mut ev = std::mem::take(&mut self.ev);
                self.det.meter(pos, level_dbfs, &mut ev);
                self.events(&mut ev);
                self.ev = ev;
                self.advance();
            }
        }
    }

    fn feed(&mut self, x12: &[i16]) {
        self.next12 += x12.len() as u64;
        let mut x8 = std::mem::take(&mut self.x8);
        x8.clear();
        self.rs.process(x12, &mut x8);
        let p0 = self.pos;
        self.pos += x8.len() as u64;
        self.ring.extend(x8.iter().copied());
        let cap = (RING_S * AUDIO_RATE as u64) as usize;
        while self.ring.len() > cap {
            self.ring.pop_front();
            self.ring_start += 1;
        }
        let mut ev = std::mem::take(&mut self.ev);
        self.det.audio(p0, &x8, &mut ev);
        self.events(&mut ev);
        self.ev = ev;
        self.x8 = x8;
        self.advance();
    }

    fn events(&mut self, ev: &mut Vec<Event>) {
        for e in ev.drain(..) {
            match e {
                Event::Start(at) => self.start(at),
                Event::End(at) => {
                    let post = (self.cfg.post_roll_s * AUDIO_RATE as f64) as u64;
                    if let Some(c) = self.cur.as_mut() {
                        c.active = false;
                        c.end_at = Some(at + post);
                    }
                }
                Event::Data { pos, payload } => {
                    if let Some(c) = self.cur.as_mut() {
                        if let (Some(d), true) = (c.data.as_mut(), pos >= c.start) {
                            let rel = (pos - c.start) as u32;
                            let mut b = Vec::with_capacity(6 + payload.len());
                            b.extend_from_slice(&rel.to_le_bytes());
                            b.extend_from_slice(&(payload.len() as u16).to_le_bytes());
                            b.extend_from_slice(&payload);
                            if let Err(e) = d.write_all(&b) {
                                tracing::warn!("recorder {}: {e}", self.cfg.id);
                            }
                        }
                    }
                }
            }
        }
    }

    fn start(&mut self, at: u64) {
        if let Some(c) = self.cur.as_mut() {
            c.active = true;
            c.end_at = None;
            return;
        }
        let pre = (self.cfg.pre_roll_s * AUDIO_RATE as f64) as u64;
        let start = at.saturating_sub(pre).max(self.ring_start).max(self.last_close).min(self.pos);
        let lnb = self.sh.nb.radio.lock().unwrap().lnb_lo_hz;
        let mut meta = OverMeta {
            recorder: self.cfg.id.clone(),
            mode: self.cfg.mode.clone(),
            state: "recording".into(),
            start: self.utc(start),
            signal_start: self.utc(at),
            freq_hz: self.cfg.freq_hz,
            downlink_hz: self.cfg.freq_hz + lnb,
            audio_rate: AUDIO_RATE,
            ..Default::default()
        };
        meta.post.state = "none".into();
        let r = {
            let mut st = self.sh.store.lock().unwrap();
            match st.as_mut() {
                Some(s) => s.create(&mut meta).map_err(|e| e.to_string()),
                None => Err("no store".into()),
            }
        };
        let dir = match r {
            Ok(d) => d,
            Err(e) => {
                self.sh.set_error(Some(format!("recorder {}: {e}", self.cfg.id)));
                return;
            }
        };
        let wav = match WavWriter::create(&dir.join("audio.wav"), AUDIO_RATE) {
            Ok(w) => w,
            Err(e) => {
                self.sh.set_error(Some(format!("recorder {}: {e}", self.cfg.id)));
                return;
            }
        };
        let data = self.det.data_file().and_then(|(name, hdr)| {
            let mut f = BufWriter::new(File::create(dir.join(name)).ok()?);
            f.write_all(&hdr).ok()?;
            Some(f)
        });
        tracing::info!("recorder {}: over {} started", self.cfg.id, meta.id);
        self.sh.publish_over(&meta);
        self.cur = Some(Cur { meta, dir, wav, data, start, written: start, active: true, end_at: None });
        self.busy.store(true, Ordering::Relaxed);
    }

    /// Write the audio so far; close at the end (+ post-roll) or split at max_s.
    fn advance(&mut self) {
        let Some(c) = self.cur.as_mut() else { return };
        if c.written < self.pos {
            let from = (c.written.max(self.ring_start) - self.ring_start) as usize;
            let to = (self.pos - self.ring_start) as usize;
            let (a, b) = self.ring.as_slices();
            let mut chunk: Vec<i16> = Vec::with_capacity(to - from);
            for k in from..to {
                chunk.push(if k < a.len() { a[k] } else { b[k - a.len()] });
            }
            if let Err(e) = c.wav.write(&chunk) {
                tracing::warn!("recorder {}: {e}", self.cfg.id);
            }
            c.written = self.pos;
        }
        if let Some(e) = c.end_at {
            if self.pos >= e {
                self.close(e);
                return;
            }
        }
        let max = (self.cfg.max_s * AUDIO_RATE as f64) as u64;
        if self.pos - c.start >= max {
            let active = c.active;
            let at = self.pos;
            self.close(at);
            self.det.split(at);
            if active {
                self.start(at);
            }
        }
    }

    /// Close the current over with its audio ending at stream position `at`.
    fn close(&mut self, at: u64) {
        let Some(c) = self.cur.take() else { return };
        self.busy.store(false, Ordering::Relaxed);
        let Cur { mut meta, dir, wav, data, start, .. } = c;
        let n = at.saturating_sub(start);
        let res = wav.finish_at(AUDIO_RATE, n);
        if let Some(mut d) = data {
            let _ = d.flush();
        }
        self.last_close = at;
        let signal = self.det.signal_s();
        meta.info = self.det.take_summary();
        meta.state = "done".into();
        meta.duration_s = round(res.unwrap_or(0) as f64 / AUDIO_RATE as f64, 3);
        meta.signal_s = round(signal, 2);
        let keep = signal >= self.cfg.min_s && meta.duration_s > 0.0;
        if keep && meta.mode == "rade" {
            meta.post.state = "pending".into();
        }
        let mut st = self.sh.store.lock().unwrap();
        let Some(s) = st.as_mut() else { return };
        if !keep {
            let _ = s.delete(&meta.id);
            drop(st);
            self.discarded += 1;
            tracing::info!("recorder {}: over {} discarded ({signal:.1} s of signal)", self.cfg.id, meta.id);
            self.sh.publish_deleted(&meta.id, "too_short");
            return;
        }
        let r = s.update(&meta);
        drop(st);
        self.overs += 1;
        match r {
            Ok(m) => {
                tracing::info!("recorder {}: over {} closed, {:.1} s ({:.1} s signal)", self.cfg.id, m.id, m.duration_s, m.signal_s);
                self.sh.publish_over(&m);
                if m.post.state == "pending" && self.sh.cfg.lock().unwrap().decode {
                    self.sh.post(Job::Decode(m.id.clone()));
                }
                let _ = dir;
            }
            Err(e) => tracing::warn!("recorder {}: {e}", self.cfg.id),
        }
        self.sh.retention();
    }

    /// The thread: messages until `stop`; the open over is closed at the end.
    pub fn run(mut self, rx: Receiver<Msg>, stop: Arc<AtomicBool>, status: Arc<std::sync::Mutex<Value>>) {
        super::set_nice(5);
        let mut last = Instant::now();
        while !stop.load(Ordering::SeqCst) {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if last.elapsed() >= Duration::from_millis(500) {
                last = Instant::now();
                *status.lock().unwrap() = self.status();
            }
        }
        self.close(self.pos);
        *status.lock().unwrap() = self.status();
    }
}
