//! The background narrowband recorder (api.md 6.6).
//!
//! Each enabled recorder channel ([`crate::config::RecChannelCfg`]) takes a
//! narrowband channel of its own (one of the user channels, as the FT8
//! decoder does), parks on its frequency and records what its mode's
//! detector finds, unattended:
//!
//! | mode | records while | stores | post-processing |
//! |---|---|---|---|
//! | `usb`, `lsb`, `cw` | the level is over the noise floor ([`gate::PowerGate`]) | the audio | none |
//! | `rade` | RADE V1 is in sync ([`rade`], feature `rade`) | the audio and the demodulated latents | RADE decoder + FARGAN -> speech |
//!
//! Threads: one per channel in real time ([`worker`], nice 5), fed by the
//! narrowband thread through a bounded queue ([`RecLink`]); one shared
//! post-processing thread ("recpost", nice [`crate::config::RecorderCfg::nice`],
//! one core at most) that decodes the stored overs in order, and runs
//! re-demodulations on request. The store ([`store`]) keeps an over per
//! directory, with a size and an age limit (oldest first).

pub mod gate;
#[cfg(feature = "rade")]
pub mod rade;
pub mod resample;
pub mod rest;
pub mod store;
pub mod worker;

use crate::config::{RecChannelCfg, RecorderCfg};
use crate::ft8d::LinkState;
use crate::hub::{Hub, Stream};
use crate::nb::session::SessionCfg;
use crate::nb::NbShared;
use crate::util::{round, unix_time};
use axum::extract::ws::Message;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use store::{OverMeta, Store};
use worker::{Msg, Worker};

/// RADE is built in: plutosatd's `rade` feature and plutosat-rade's C
/// code (built only when its sources and clang are there).
pub fn rade_available() -> bool {
    #[cfg(feature = "rade")]
    return plutosat_rade::native::AVAILABLE;
    #[cfg(not(feature = "rade"))]
    return false;
}

/// Why the RADE mode does not run.
pub const RADE_UNAVAILABLE: &str =
    "RADE is not available in this plutosatd build (crates/plutosat-rade/fetch-sources.sh and clang were missing at build time)";

/// Messages queued per channel (audio blocks of 30 ms, meter readings: about 30 s).
const QUEUE: usize = 2048;

/// The link between the narrowband thread and one recorder channel.
pub struct RecLink {
    /// The recorder channel's id (its channel's owner is "rec:<id>").
    pub id: String,
    /// The channel it wants (None: none).
    pub want: Mutex<Option<SessionCfg>>,
    pub state: Mutex<LinkState>,
    tx: SyncSender<Msg>,
    pub dropped: AtomicU64,
    /// An over is being recorded (the beacon lock then ramps its
    /// correction instead of jumping).
    pub recording: Arc<AtomicBool>,
}

impl RecLink {
    pub fn owner(&self) -> String {
        format!("rec:{}", self.id)
    }

    /// Queue a message (dropped, and counted, if the recorder is behind).
    pub fn push(&self, m: Msg) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(m) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue a message, waiting while the queue is full (tests that feed
    /// faster than real time).
    pub fn push_wait(&self, m: Msg) {
        let _ = self.tx.send(m);
    }
}

/// Work for the post-processing thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    /// Decode an over (RADE).
    Decode(String),
    /// Demodulate an over's audio again with these frequency shifts, then decode it.
    Redemod(String, Vec<f64>),
}

/// Shared by the API, the channel threads and the post-processing thread.
pub struct RecShared {
    pub cfg: Mutex<RecorderCfg>,
    pub store: Mutex<Option<Store>>,
    error: Mutex<Option<String>>,
    hub: Arc<Hub>,
    pub nb: Arc<NbShared>,
    post_tx: Mutex<Sender<Job>>,
    post_status: Mutex<Value>,
    queued: Mutex<Vec<Job>>,
}

pub fn set_nice(nice: i32) {
    // SAFETY: plain syscalls on the calling thread
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        if libc::setpriority(libc::PRIO_PROCESS as _, tid, nice) != 0 {
            tracing::warn!("recorder: nice {nice}: {}", std::io::Error::last_os_error());
        }
    }
}

fn thread_cpu_s() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
}

impl RecShared {
    fn set_error(&self, e: Option<String>) {
        let mut g = self.error.lock().unwrap();
        if *g != e {
            if let Some(m) = &e {
                tracing::warn!("{m}");
                self.hub.event("error", "recorder", m);
            }
            *g = e;
        }
    }

    fn publish(&self, v: Value) {
        self.hub.publish_control(&[Stream::Recorder], Message::Text(v.to_string().into()));
    }

    fn publish_over(&self, m: &OverMeta) {
        self.publish(json!({"type": "recorder.over", "over": m}));
    }

    fn publish_deleted(&self, id: &str, reason: &str) {
        self.publish(json!({"type": "recorder.deleted", "id": id, "reason": reason}));
    }

    fn post(&self, j: Job) {
        self.queued.lock().unwrap().push(j.clone());
        let _ = self.post_tx.lock().unwrap().send(j);
    }

    /// Apply the size and age limits.
    fn retention(&self) {
        let c = self.cfg.lock().unwrap().clone();
        let gone = match self.store.lock().unwrap().as_mut() {
            Some(s) => s.enforce((c.max_mb * 1e6) as u64, c.retention_days * 86400.0, unix_time()),
            None => return,
        };
        for id in gone {
            tracing::info!("recorder: over {id} deleted (retention)");
            self.publish_deleted(&id, "retention");
        }
    }

    fn update_meta(&self, m: &OverMeta) -> Result<OverMeta, String> {
        let r = match self.store.lock().unwrap().as_mut() {
            Some(s) => s.update(m).map_err(|e| e.to_string()),
            None => Err("no store".into()),
        };
        if let Ok(m) = &r {
            self.publish_over(m);
        }
        r
    }

    fn meta(&self, id: &str) -> Option<(OverMeta, PathBuf)> {
        let st = self.store.lock().unwrap();
        let s = st.as_ref()?;
        Some((s.get(id)?.clone(), s.path(id)))
    }
}

struct Chan {
    cfg: RecChannelCfg,
    link: Arc<RecLink>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    status: Arc<Mutex<Value>>,
    error: Option<String>,
}

/// The recorder (API side).
pub struct Recorder {
    pub shared: Arc<RecShared>,
    chans: Mutex<Vec<Chan>>,
    post_stop: Arc<AtomicBool>,
    post_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Recorder {
    pub fn new(cfg: RecorderCfg, hub: Arc<Hub>, nb: Arc<NbShared>) -> Recorder {
        let (tx, rx) = channel();
        let shared = Arc::new(RecShared {
            cfg: Mutex::new(cfg.clone()),
            store: Mutex::new(None),
            error: Mutex::new(None),
            hub,
            nb,
            post_tx: Mutex::new(tx),
            post_status: Mutex::new(json!({"state": "idle"})),
            queued: Mutex::new(Vec::new()),
        });
        let post_stop = Arc::new(AtomicBool::new(false));
        let (sh, st) = (shared.clone(), post_stop.clone());
        let post_thread = std::thread::Builder::new().name("recpost".into()).spawn(move || post_run(sh, rx, st)).expect("spawn recpost");
        let r = Recorder { shared, chans: Mutex::new(Vec::new()), post_stop, post_thread: Mutex::new(Some(post_thread)) };
        r.set_config(cfg);
        r
    }

    fn open_store(&self, dir: &str) {
        let any = self.shared.cfg.lock().unwrap().channels.iter().any(|c| c.enabled);
        let have = self.shared.store.lock().unwrap().as_ref().is_some_and(|s| s.dir == Path::new(dir));
        if have || (!any && !Path::new(dir).exists()) {
            // no store needed yet: nothing enabled, nothing recorded
            return;
        }
        match Store::open(Path::new(dir)) {
            Ok(s) => {
                let pending: Vec<String> = s.list().iter().filter(|o| o.post.state == "pending").map(|o| o.id.clone()).collect();
                tracing::info!("recorder: store {dir}: {} overs", s.list().len());
                *self.shared.store.lock().unwrap() = Some(s);
                self.shared.set_error(None);
                if self.shared.cfg.lock().unwrap().decode {
                    for id in pending {
                        self.shared.post(Job::Decode(id));
                    }
                }
                self.shared.retention();
            }
            Err(e) => {
                *self.shared.store.lock().unwrap() = None;
                self.shared.set_error(Some(format!("recorder: store {dir}: {e}")));
            }
        }
    }

    /// A new configuration (validated): the store is reopened if its
    /// directory changed; channels whose settings changed start again (an
    /// over being recorded on them is closed).
    pub fn set_config(&self, cfg: RecorderCfg) {
        let old_dir = self.shared.cfg.lock().unwrap().dir.clone();
        *self.shared.cfg.lock().unwrap() = cfg.clone();
        let mut chans = self.chans.lock().unwrap();
        // stop what changed or went
        let mut keep = Vec::new();
        for mut c in chans.drain(..) {
            let same = cfg.channels.iter().any(|n| *n == c.cfg && n.enabled) && old_dir == cfg.dir;
            if same && c.thread.is_some() {
                keep.push(c);
            } else {
                stop_chan(&mut c);
                self.shared.nb.recorders.lock().unwrap().retain(|l| !Arc::ptr_eq(l, &c.link));
            }
        }
        *chans = keep;
        drop(chans);
        if old_dir != cfg.dir {
            *self.shared.store.lock().unwrap() = None;
        }
        self.open_store(&cfg.dir);
        let mut chans = self.chans.lock().unwrap();
        for c in cfg.channels.iter().filter(|c| c.enabled) {
            if chans.iter().any(|k| k.cfg == *c) {
                continue;
            }
            chans.push(self.start_chan(c.clone()));
        }
        // disabled channels are listed too
        for c in cfg.channels.iter().filter(|c| !c.enabled) {
            let (tx, _rx) = sync_channel(1);
            let link = Arc::new(RecLink { id: c.id.clone(), want: Mutex::new(None), state: Mutex::new(LinkState::default()), tx, dropped: AtomicU64::new(0), recording: Arc::default() });
            chans.push(Chan { cfg: c.clone(), link, stop: Arc::new(AtomicBool::new(true)), thread: None, status: Arc::new(Mutex::new(Value::Null)), error: None });
        }
        let order: Vec<String> = cfg.channels.iter().map(|c| c.id.clone()).collect();
        chans.sort_by_key(|c| order.iter().position(|o| *o == c.cfg.id));
    }

    fn start_chan(&self, c: RecChannelCfg) -> Chan {
        let (tx, rx) = sync_channel(QUEUE);
        let link = Arc::new(RecLink { id: c.id.clone(), want: Mutex::new(Some(c.session())), state: Mutex::new(LinkState::default()), tx, dropped: AtomicU64::new(0), recording: Arc::default() });
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Value::Null));
        let (thread, error) = match Worker::new(c.clone(), self.shared.clone(), link.recording.clone()) {
            Ok(w) => {
                let (st, stat) = (stop.clone(), status.clone());
                let t = std::thread::Builder::new().name(format!("rec-{}", c.id)).spawn(move || w.run(rx, st, stat)).expect("spawn recorder");
                self.shared.nb.recorders.lock().unwrap().push(link.clone());
                (Some(t), None)
            }
            Err(e) => (None, Some(e)),
        };
        Chan { cfg: c, link, stop, thread, status, error }
    }

    /// `GET /api/recorder`, `recorder.status`.
    pub fn status_json(&self) -> Value {
        let cfg = self.shared.cfg.lock().unwrap().clone();
        let lnb = self.shared.nb.radio.lock().unwrap().lnb_lo_hz;
        let chans: Vec<Value> = self
            .chans
            .lock()
            .unwrap()
            .iter()
            .map(|c| {
                let link = c.link.state.lock().unwrap().clone();
                let state = if !c.cfg.enabled {
                    "off"
                } else if c.error.is_some() || link.error.is_some() {
                    "error"
                } else if link.channel.is_some() {
                    "running"
                } else {
                    "waiting"
                };
                json!({
                    "id": c.cfg.id, "mode": c.cfg.mode, "enabled": c.cfg.enabled, "state": state,
                    "error": c.error.clone().or(link.error),
                    "freq_hz": c.cfg.freq_hz, "downlink_hz": c.cfg.freq_hz + lnb,
                    "channel": link.channel, "session": link.session,
                    "live": c.status.lock().unwrap().clone(),
                    "blocks_dropped": c.link.dropped.load(Ordering::Relaxed),
                })
            })
            .collect();
        let st = self.shared.store.lock().unwrap();
        let (n, bytes, pending) = st.as_ref().map_or((0, 0, 0), |s| (s.list().len(), s.total_bytes(), s.list().iter().filter(|o| o.post.state == "pending").count()));
        let dir_ok = st.is_some();
        drop(st);
        json!({
            "rade_available": rade_available(),
            "error": self.shared.error.lock().unwrap().clone(),
            "store": {"dir": cfg.dir, "open": dir_ok, "overs": n, "used_mb": round(bytes as f64 / 1e6, 2), "max_mb": cfg.max_mb, "retention_days": cfg.retention_days},
            "channels": chans,
            "post": {"pending": pending, "current": self.shared.post_status.lock().unwrap().clone()},
            "config": cfg,
        })
    }

    /// Overs (newest first): of one recorder, starting before `before` (UTC s), at most `limit`.
    pub fn overs_json(&self, recorder: Option<&str>, before: Option<f64>, limit: usize) -> Value {
        let st = self.shared.store.lock().unwrap();
        let Some(s) = st.as_ref() else { return json!({"overs": [], "total": 0}) };
        let v: Vec<&OverMeta> = s
            .list()
            .iter()
            .rev()
            .filter(|o| recorder.is_none_or(|r| o.recorder == r))
            .filter(|o| before.is_none_or(|b| o.start < b))
            .collect();
        json!({"overs": v.iter().take(limit).collect::<Vec<_>>(), "total": v.len()})
    }

    pub fn over(&self, id: &str) -> Option<OverMeta> {
        self.shared.meta(id).map(|(m, _)| m)
    }

    /// The path of an over's file ("audio.wav", "speech.wav", "rade.sym").
    pub fn file(&self, id: &str, name: &str) -> Option<PathBuf> {
        if !store::valid_id(id) {
            return None;
        }
        let (_, dir) = self.shared.meta(id)?;
        let p = dir.join(name);
        p.is_file().then_some(p)
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        if let Some(m) = self.over(id) {
            if m.state == "recording" {
                return Err("the over is being recorded".into());
            }
            if m.post.state == "running" {
                return Err("the over is being decoded".into());
            }
        }
        let r = match self.shared.store.lock().unwrap().as_mut() {
            Some(s) => s.delete(id).map_err(|e| e.to_string()),
            None => Ok(false),
        };
        if r == Ok(true) {
            self.shared.publish_deleted(id, "deleted");
        }
        r
    }

    /// Queue a re-demodulation of a RADE over from its audio.
    pub fn redemod(&self, id: &str, shifts: Vec<f64>) -> Result<OverMeta, String> {
        let mut m = self.over(id).ok_or_else(|| format!("no over {id}"))?;
        if m.mode != "rade" {
            return Err(format!("over {id} is not RADE"));
        }
        if m.state == "recording" || m.post.state == "running" {
            return Err("the over is busy".into());
        }
        m.post.state = "pending".into();
        m.post.error = None;
        let m = self.shared.update_meta(&m)?;
        self.shared.post(Job::Redemod(id.into(), shifts));
        Ok(m)
    }

    /// Queue a decode of an over (again).
    pub fn decode(&self, id: &str) -> Result<OverMeta, String> {
        let mut m = self.over(id).ok_or_else(|| format!("no over {id}"))?;
        if m.mode != "rade" {
            return Err(format!("over {id} has no post-processing"));
        }
        if m.state == "recording" || m.post.state == "running" {
            return Err("the over is busy".into());
        }
        m.post.state = "pending".into();
        let m = self.shared.update_meta(&m)?;
        self.shared.post(Job::Decode(id.into()));
        Ok(m)
    }

    pub fn shutdown(&self) {
        for c in self.chans.lock().unwrap().iter_mut() {
            stop_chan(c);
        }
        self.shared.nb.recorders.lock().unwrap().clear();
        self.post_stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.post_thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

fn stop_chan(c: &mut Chan) {
    *c.link.want.lock().unwrap() = None;
    c.stop.store(true, Ordering::SeqCst);
    if let Some(t) = c.thread.take() {
        let _ = t.join();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ------------------------------------------------------------------ post-processing

fn post_run(sh: Arc<RecShared>, rx: Receiver<Job>, stop: Arc<AtomicBool>) {
    let mut nice = sh.cfg.lock().unwrap().nice;
    set_nice(nice);
    let mut last_ret = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let n = sh.cfg.lock().unwrap().nice;
        if n != nice {
            nice = n;
            set_nice(nice);
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(j) => {
                sh.queued.lock().unwrap().retain(|q| *q != j);
                if let Err(e) = run_job(&sh, &j, &stop) {
                    tracing::warn!("recorder: {j:?}: {e}");
                }
                *sh.post_status.lock().unwrap() = json!({"state": "idle"});
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if last_ret.elapsed() >= Duration::from_secs(60) {
            last_ret = Instant::now();
            sh.retention();
        }
    }
}

fn run_job(sh: &RecShared, j: &Job, _stop: &AtomicBool) -> Result<(), String> {
    let (id, shifts) = match j {
        Job::Decode(id) => (id.clone(), None),
        Job::Redemod(id, s) => (id.clone(), Some(s.clone())),
    };
    let Some((mut m, dir)) = sh.meta(&id) else { return Ok(()) };
    if m.state == "recording" || m.mode != "rade" {
        return Ok(());
    }
    *sh.post_status.lock().unwrap() = json!({"id": id, "job": if shifts.is_some() { "redemod" } else { "decode" }});
    m.post.state = "running".into();
    m = sh.update_meta(&m)?;
    let c0 = thread_cpu_s();
    let r = post_rade(&mut m, &dir, shifts.as_deref());
    let cpu = thread_cpu_s() - c0;
    m.post.cpu_s = Some(round(cpu, 2));
    m.post.rtf = (m.signal_s > 0.0).then(|| round(cpu / m.signal_s, 3));
    m.post.at = Some(round(unix_time(), 3));
    match r {
        Ok(true) => {
            m.post.state = "done".into();
            m.post.error = None;
        }
        Ok(false) => {
            // a false sync: not a RADE signal
            tracing::info!("recorder: over {id} rejected (false sync)");
            if let Some(s) = sh.store.lock().unwrap().as_mut() {
                let _ = s.delete(&id);
            }
            sh.publish_deleted(&id, "false_sync");
            return Ok(());
        }
        Err(e) => {
            m.post.state = "failed".into();
            m.post.error = Some(e);
        }
    }
    sh.update_meta(&m)?;
    Ok(())
}

/// Decode (and first re-demodulate) a RADE over. Ok(false): reject it.
#[cfg(feature = "rade")]
fn post_rade(m: &mut OverMeta, dir: &Path, shifts: Option<&[f64]>) -> Result<bool, String> {
    use self::rade::*;
    if !rade_available() {
        return Err(RADE_UNAVAILABLE.into());
    }
    let sym = dir.join(SYM_FILE);
    if let Some(shifts) = shifts {
        let (_, audio) = store::read_wav(&dir.join("audio.wav")).map_err(|e| format!("audio.wav: {e}"))?;
        let (recs, shift, summary) = redemodulate(&audio, shifts);
        let rt = dir.join("rade.rt.sym");
        if sym.exists() && !rt.exists() {
            std::fs::rename(&sym, &rt).map_err(|e| e.to_string())?;
        }
        let mut b = SYM_MAGIC.to_vec();
        for r in &recs {
            // re-encode as the recorder writes them
            let f = plutosat_rade::native::Frame {
                pos: r.pos as i64,
                pilots_ok: r.pilots_ok,
                snr_db: r.snr_db,
                freq_hz: r.freq_hz,
                z: if r.eoo { Vec::new() } else { r.values.clone() },
                eoo: r.eoo.then(|| r.values.clone()),
            };
            b.extend(record_bytes(r.pos, &payload_of(&f, r.backfilled)));
        }
        std::fs::write(&sym, b).map_err(|e| e.to_string())?;
        m.info["redemod"] = json!({"shift_hz": shift, "shifts_hz": shifts, "result": summary});
        m.signal_s = round(recs.iter().filter(|r| !r.eoo).count() as f64 * 0.12, 2);
    }
    let b = std::fs::read(&sym).map_err(|e| format!("{SYM_FILE}: {e}"))?;
    let recs = parse_sym(&b)?;
    let r = decode(&recs, Some(&dir.join("speech.wav")), false).map_err(|e| e.to_string())?;
    if r.rejected {
        return Ok(false);
    }
    m.post.info = json!({
        "frames": r.frames, "segments": r.segments, "speech_s": round(r.speech_s, 2),
        "uw_seconds": r.uw_seconds, "uw_fail_s": r.uw_fail_s,
    });
    Ok(true)
}

#[cfg(feature = "rade")]
fn payload_of(f: &plutosat_rade::native::Frame, backfilled: bool) -> Vec<u8> {
    rade::frame_payload(f, backfilled)
}

#[cfg(not(feature = "rade"))]
fn post_rade(_m: &mut OverMeta, _dir: &Path, _shifts: Option<&[f64]>) -> Result<bool, String> {
    Err(RADE_UNAVAILABLE.into())
}
