//! Narrowband receive (M4): the nbiq core, its user channels and the
//! overview, the users' sessions and their audio.
//!
//! One std thread ("nbiq") owns the core while it is needed (a session
//! exists or someone watches the overview; released [`NbCfg::linger_s`]
//! after the last use, so `plutosat nbiq` can take it again). Every 10 ms
//! period (the core's interrupt) it reads each session's ring once (the
//! data of a channel goes to exactly one consumer: its session, or the
//! own channel of a background task: the FT8 / FT4 decoder,
//! [`crate::ft8d`], or a recorder channel, [`crate::recorder`]) and runs the
//! session's [`dsp::ChannelDsp`] (a background task's audio goes to its
//! thread);
//! the overview channel's ring is never read (its samples reach the PL FFT
//! through the core's tap). Audio blocks and meter readings go straight to
//! the session's WebSocket client.
//!
//! | channel | rate | use |
//! |---|---|---|
//! | 0..3, 5..7 | 48 kS/s (R 125) | user sessions and background tasks ([`alloc`]), one each |
//! | 4 | 600 kS/s (R 10) | overview, PL FFT source `nbiq` / NB_CH 4 |
//!
//! An nbiq 2.0 core (five channels) has user channels 0..3 only; the plan
//! ([`hw::Plan`]) and the allocator follow the core when it is opened.
//!
//! Beacon lock ([`crate::beacon`]): a background channel of its own on a
//! beacon; the correction it measures (`c`, Hz) moves every channel: a
//! session at dial f is received at f + c (the fine-tune NCO takes the
//! correction, in steps of at most `beacon.max_step_hz` per period; the
//! channel's NCO only when the recentring rule says so), the overview's NCO
//! follows it, and every frequency reported (channel centres, spectrum
//! and zoom frames) is a dial frequency (actual - c).
//!
//! VFO: the session's dial frequency is reached by the fine-tune NCO in
//! the ARM while the passband stays within [`NbCfg::recentre_hz`] of the
//! nbiq channel centre; beyond that the channel's NCO is moved (one FINC
//! write, phase-continuous in the core; no other channel is touched).

pub mod alloc;
pub mod band;
pub mod dsp;
pub mod fake;
pub mod hw;
pub mod session;

use crate::config::{NbCfg, RadioCfg};
use crate::hub::{Hub, Stream, NB_AUDIO_STREAM, NB_METER_KEY};
use crate::proto;
use crate::queue::Media;
use crate::util::{round, unix_time};
use alloc::{Allocator, Owner};
use axum::body::Bytes;
use axum::extract::ws::Message;
use dsp::{ChannelDsp, Out};
use hw::{user_channels, NbFactory, NbiqHw, Plan, CHANNELS, OVERVIEW_CH, OVERVIEW_RATE, USER_RATE};
use plutosat_dsp::nbiq::finc_for;
use serde_json::{json, Value};
use session::SessionCfg;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Audio sample rate.
pub const AUDIO_RATE: u32 = 12000;
/// Zoom transform length (11.7 Hz bins at 48 kS/s).
pub const ZOOM_N: usize = 4096;

/// An error of a narrowband request, with its HTTP status and a code.
#[derive(Debug, Clone, PartialEq)]
pub struct NbError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl NbError {
    fn new(status: u16, code: &'static str, m: impl Into<String>) -> NbError {
        NbError { status, code, message: m.into() }
    }
    pub fn bad(m: impl Into<String>) -> NbError {
        NbError::new(400, "invalid", m)
    }
    fn gone() -> NbError {
        NbError::new(503, "unavailable", "narrowband thread gone")
    }
}

/// An nbiq channel the PL FFT can take.
#[derive(Debug, Clone, PartialEq)]
pub struct FftSrc {
    pub ch: u8,
    pub fs: f64,
    pub centre_hz: f64,
    /// The client a zoom goes to (user channels).
    pub client: Option<u64>,
}

/// What the API and the spectrum thread read.
pub struct NbShared {
    pub available: bool,
    pub fs: f64,
    pub cfg: Mutex<NbCfg>,
    pub radio: Mutex<RadioCfg>,
    /// The plan for an nbiq 2.1 core (None: the ADC rate gives none); the
    /// thread uses the one of the core it opened.
    pub plan: Option<Plan>,
    pub alloc: Mutex<Allocator>,
    /// Session objects (JSON), kept by the thread.
    pub sessions: Mutex<Vec<Value>>,
    /// The core is open.
    pub running: AtomicBool,
    pub overview_on: AtomicBool,
    pub error: Mutex<Option<String>>,
    pub stats: Mutex<Value>,
    pub fft: Mutex<Vec<FftSrc>>,
    next_id: AtomicU32,
    /// What the last `nb.sessions` broadcast carried (sent on a change).
    sessions_sig: Mutex<String>,
    /// The background FT8 / FT4 decoder (set by [`crate::ft8d::Ft8d::new`]).
    pub ft8: Mutex<Option<Arc<crate::ft8d::Link>>>,
    /// The background recorder's channels (set by [`crate::recorder::Recorder`]).
    pub recorders: Mutex<Vec<Arc<crate::recorder::RecLink>>>,
    /// Transform lengths the FFT computes (set by the spectrum thread; a
    /// 1.0 core: 4096 only).
    pub fft_lens: Mutex<&'static [u32]>,
    /// The beacon lock: its settings, status and the correction applied.
    pub beacon: Arc<crate::beacon::Shared>,
}

impl NbShared {
    /// nbiq channels the FFT may take now.
    pub fn fft_sources(&self) -> Vec<FftSrc> {
        self.fft.lock().unwrap().clone()
    }

    /// The overview's transform length in use: the configured one if the
    /// FFT computes it, else the largest below (a 1.0 core: 4096).
    pub fn fft_len(&self) -> u32 {
        crate::spectrum::fit_len(self.cfg.lock().unwrap().fft_len, *self.fft_lens.lock().unwrap())
    }

    /// The overview / NB configuration object (`GET /api/nb`, `nb.config`).
    pub fn config_json(&self) -> Value {
        let n = self.fft_len();
        let c = self.cfg.lock().unwrap().clone();
        let r = self.radio.lock().unwrap().clone();
        let a = self.alloc.lock().unwrap().clone();
        json!({
            "available": self.available,
            "enabled": c.enabled,
            "running": self.running.load(Ordering::SeqCst),
            "error": self.error.lock().unwrap().clone(),
            "source": c.source,
            "centre_hz": c.centre_hz,
            "offset_hz": c.centre_hz - r.rx_lo_hz,
            "rx_lo_hz": r.rx_lo_hz,
            "lnb_lo_hz": r.lnb_lo_hz,
            "downlink_centre_hz": c.centre_hz + r.lnb_lo_hz,
            "rate_hz": OVERVIEW_RATE,
            "span_hz": OVERVIEW_RATE,
            "bins": n,
            "bin_hz": OVERVIEW_RATE / n as f64,
            "fft_len": n,
            "fft_len_config": c.fft_len,
            "fps": c.fps,
            "vfo_min_hz": c.centre_hz - session::VFO_SPAN_HALF,
            "vfo_max_hz": c.centre_hz + session::VFO_SPAN_HALF,
            "channels": a.channels(),
            "channels_free": a.free(),
            "channel_rate_hz": USER_RATE,
            "zoom": {"rate_hz": USER_RATE, "bins": ZOOM_N, "bin_hz": USER_RATE / ZOOM_N as f64, "fps": c.zoom_fps, "computed": "arm"},
            "audio": {"rate": AUDIO_RATE, "format": "s16le", "channels": 1,
                      "block_samples": block_samples(&c), "max_queue_ms": c.audio_max_ms},
            "meter_hz": c.meter_hz,
            "recentre_hz": c.recentre_hz,
            "modes": session::MODES,
            "filters": {"usb": session::SSB_FILTERS, "lsb": session::SSB_FILTERS, "cw": session::CW_FILTERS},
            "agc": session::AGC_PRESETS,
            "defaults": SessionCfg { freq_hz: c.centre_hz, ..Default::default() },
            "smeter_cal_db": c.smeter_cal_db,
            "beacon": self.beacon.summary(),
        })
    }

    /// Channel table for `GET /api/nb`.
    pub fn channels_json(&self) -> Value {
        let a = self.alloc.lock().unwrap();
        let mut chans = a.list();
        chans.push(OVERVIEW_CH);
        chans.sort_unstable();
        let v: Vec<Value> = chans
            .into_iter()
            .map(|c| match a.owner(c) {
                _ if c == OVERVIEW_CH => json!({"channel": c, "state": if self.overview_on.load(Ordering::SeqCst) { "overview" } else { "off" }}),
                None => json!({"channel": c, "state": "free", "owner": null}),
                Some(Owner::Session { id }) => json!({"channel": c, "state": "session", "owner": a.owner(c), "session": id}),
                Some(o) => json!({"channel": c, "state": "reserved", "owner": o}),
            })
            .collect();
        Value::Array(v)
    }

    pub fn session(&self, id: u32) -> Option<Value> {
        self.sessions.lock().unwrap().iter().find(|s| s["id"] == id).cloned()
    }
}

/// One zoom spectrum (Blackman-Harris, dBFS as the PL FFT's).
fn zoom_db(fft: &crate::spectrum::Fft, win: &[f32], x: &[[f32; 2]]) -> Vec<f32> {
    let n = x.len();
    let mut y: Vec<[f32; 2]> = x.iter().zip(win).map(|(v, w)| [v[0] * w, v[1] * w]).collect();
    fft.run(&mut y);
    let wsum: f32 = win.iter().sum();
    let r = band::FS_AMP as f32 * wsum;
    let k = 1.0 / (r * r);
    (0..n)
        .map(|j| {
            let v = y[(j + n / 2) % n];
            let p = (v[0] * v[0] + v[1] * v[1]) * k;
            if p > 1e-30 {
                10.0 * p.log10()
            } else {
                -300.0
            }
        })
        .collect()
}

fn block_samples(c: &NbCfg) -> usize {
    (c.audio_block_ms * 1e-3 * AUDIO_RATE as f64).round() as usize
}

type Reply<T> = tokio::sync::oneshot::Sender<Result<T, NbError>>;

enum Cmd {
    Open { client: u64, cfg: SessionCfg, reply: Reply<Value> },
    Update { id: u32, cfg: SessionCfg, reply: Reply<Value> },
    Close { id: u32, reason: &'static str, reply: Reply<()> },
    ClientGone(u64),
    Overview,
    Radio,
    Beacon,
    Shutdown,
}

/// The narrowband manager (API side).
pub struct Nb {
    pub shared: Arc<NbShared>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Nb {
    /// The manager; without a factory (no core) narrowband is unavailable.
    pub fn new(cfg: NbCfg, radio: RadioCfg, hub: Arc<Hub>, factory: Option<NbFactory>) -> Nb {
        Self::with_beacon(cfg, radio, hub, factory, Arc::new(crate::beacon::Shared::new(Default::default())))
    }

    /// The manager with the beacon lock's shared state.
    pub fn with_beacon(cfg: NbCfg, radio: RadioCfg, hub: Arc<Hub>, factory: Option<NbFactory>, beacon: Arc<crate::beacon::Shared>) -> Nb {
        let fs = radio.adc_rate_hz;
        let plan = match Plan::new(fs, CHANNELS) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::error!("nbiq: {e}");
                None
            }
        };
        let available = factory.is_some() && plan.is_some() && cfg.enabled;
        let shared = Arc::new(NbShared {
            available,
            fs,
            alloc: Mutex::new(Allocator::new(user_channels(CHANNELS).into_iter().take(cfg.user_channels))),
            cfg: Mutex::new(cfg),
            radio: Mutex::new(radio),
            plan,
            sessions: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
            overview_on: AtomicBool::new(false),
            error: Mutex::new(None),
            stats: Mutex::new(json!({})),
            fft: Mutex::new(Vec::new()),
            next_id: AtomicU32::new(1),
            sessions_sig: Mutex::new(String::new()),
            ft8: Mutex::new(None),
            recorders: Mutex::new(Vec::new()),
            fft_lens: Mutex::new(crate::spectrum::ALL_LENS),
            beacon,
        });
        shared.beacon.available.store(available, Ordering::SeqCst);
        *shared.beacon.status.lock().unwrap() = shared.beacon.idle_status((!available).then_some("narrowband receive is not available"));
        let (tx, thread) = match factory.filter(|_| available) {
            Some(f) => {
                let (tx, rx) = mpsc::channel();
                let sh = shared.clone();
                let t = std::thread::Builder::new().name("nbiq".into()).spawn(move || Engine::new(sh, hub, f).run(rx)).expect("spawn nbiq thread");
                (Some(tx), Some(t))
            }
            None => (None, None),
        };
        Nb { shared, tx: Mutex::new(tx), thread: Mutex::new(thread) }
    }

    fn send(&self, c: Cmd) -> Result<(), NbError> {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.send(c).map_err(|_| NbError::gone()),
            None => Err(NbError::new(503, "unavailable", "narrowband receive is not available (no nbiq core, or disabled)")),
        }
    }

    fn check(&self, cfg: &SessionCfg) -> Result<(), NbError> {
        let c = self.shared.cfg.lock().unwrap().centre_hz;
        let r = self.shared.radio.lock().unwrap().clone();
        cfg.validate(c, r.rx_lo_hz, r.adc_rate_hz).map_err(NbError::bad)
    }

    /// Open a session for WebSocket client `client` (its settings applied
    /// if it has one already).
    pub async fn open(&self, client: u64, patch: &Value) -> Result<Value, NbError> {
        if let Some(cur) = self.session_of(client) {
            let id = cur["id"].as_u64().unwrap_or(0) as u32;
            return self.update(id, patch).await;
        }
        let centre = self.shared.cfg.lock().unwrap().centre_hz;
        let mut cfg = SessionCfg { freq_hz: centre, ..Default::default() }.patched(patch).map_err(NbError::bad)?;
        if cfg.freq_hz == 0.0 {
            cfg.freq_hz = centre;
        }
        self.check(&cfg)?;
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Open { client, cfg, reply: t })?;
        r.await.map_err(|_| NbError::gone())?
    }

    /// Change a session's settings (partial).
    pub async fn update(&self, id: u32, patch: &Value) -> Result<Value, NbError> {
        let cur = self.shared.session(id).ok_or_else(|| NbError::new(404, "no_session", format!("no session {id}")))?;
        let cur: SessionCfg = serde_json::from_value(cur["config"].clone()).map_err(|e| NbError::bad(e.to_string()))?;
        let cfg = cur.patched(patch).map_err(NbError::bad)?;
        self.check(&cfg)?;
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Update { id, cfg, reply: t })?;
        r.await.map_err(|_| NbError::gone())?
    }

    pub async fn close(&self, id: u32) -> Result<(), NbError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Close { id, reason: "closed", reply: t })?;
        r.await.map_err(|_| NbError::gone())?
    }

    /// The session of a WebSocket client.
    pub fn session_of(&self, client: u64) -> Option<Value> {
        self.shared.sessions.lock().unwrap().iter().find(|s| s["client"] == client).cloned()
    }

    /// A WebSocket client disconnected: its session ends.
    pub fn client_gone(&self, client: u64) {
        let _ = self.send(Cmd::ClientGone(client));
    }

    /// The overview configuration changed (already stored in `shared.cfg`).
    pub fn overview_changed(&self) {
        let _ = self.send(Cmd::Overview);
    }

    /// The radio settings changed (LO).
    pub fn radio_changed(&self, r: &RadioCfg) {
        *self.shared.radio.lock().unwrap() = r.clone();
        let _ = self.send(Cmd::Radio);
    }

    /// The beacon lock's settings changed (already in `shared.beacon.cfg`).
    pub fn beacon_changed(&self) {
        let _ = self.send(Cmd::Beacon);
    }

    pub fn shutdown(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for Nb {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ------------------------------------------------------------------ thread

fn thread_cpu_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

struct Sess {
    id: u32,
    owner: Owner,
    /// A background task's own channel (not a user's: no client, not
    /// listed in `nb.sessions`): the owner's name ("ft8", "rec:<id>").
    bg: Option<String>,
    client: u64,
    ch: usize,
    cfg: SessionCfg,
    dsp: ChannelDsp,
    /// Actual channel centre (LO + NCO).
    centre: f64,
    finc: u32,
    rp: u32,
    created: f64,
    recentres: u32,
    lost: u64,
    seq_a: u32,
    seq_m: u32,
    cpu_ns: u64,
    cpu_last: u64,
    blocks: u64,
    /// Zoom: samples waiting for the next 4096-point frame, frames sent.
    zoom: Vec<[f32; 2]>,
    zoom_seq: u32,
}

struct Engine {
    sh: Arc<NbShared>,
    hub: Arc<Hub>,
    factory: NbFactory,
    hw: Option<Box<dyn NbiqHw>>,
    /// The plan of the core (the 2.1 plan until a core is opened).
    plan: Plan,
    sess: Vec<Sess>,
    idle_since: Option<Instant>,
    retry_at: Instant,
    reported: Option<String>,
    buf: Vec<u8>,
    iq: Vec<i16>,
    stats_at: Instant,
    cpu_last: u64,
    periods: u64,
    fft: crate::spectrum::Fft,
    win: Vec<f32>,
    /// The session whose audio goes to the FT8 decoder.
    ft8_tap: Option<u32>,
    ft8_retry: Instant,
    /// The beacon lock: tracker, its channel, the overview's actual centre,
    /// the correction the channels have.
    trk: crate::beacon::Tracker,
    bch: Option<BeaconCh>,
    bcn_retry: Instant,
    bcn_status_at: Instant,
    ov_centre: f64,
    corr: f64,
    /// The recorder channels' sessions.
    rec_taps: Vec<(u32, Arc<crate::recorder::RecLink>)>,
    rec_retry: std::collections::HashMap<String, Instant>,
}

/// The beacon's own channel.
struct BeaconCh {
    ch: usize,
    centre: f64,
    rp: u32,
    lo: f64,
}

const BEACON_OWNER: &str = "beacon";

impl Engine {
    fn new(sh: Arc<NbShared>, hub: Arc<Hub>, factory: NbFactory) -> Engine {
        let now = Instant::now();
        let bcfg = sh.beacon.cfg.lock().unwrap().clone();
        let lnb = sh.radio.lock().unwrap().lnb_lo_hz;
        let plan = sh.plan.clone().expect("nbiq: the engine runs with a plan");
        Engine {
            trk: crate::beacon::Tracker::new(bcfg, lnb, now),
            bch: None,
            bcn_retry: now,
            bcn_status_at: now,
            ov_centre: 0.0,
            corr: 0.0,
            sh,
            hub,
            factory,
            hw: None,
            plan,
            sess: Vec::new(),
            idle_since: None,
            retry_at: now,
            reported: None,
            buf: vec![0; 16384],
            iq: Vec::with_capacity(8192),
            stats_at: now,
            cpu_last: thread_cpu_ns(),
            periods: 0,
            fft: crate::spectrum::Fft::new(ZOOM_N),
            win: crate::spectrum::blackman_harris(ZOOM_N),
            ft8_tap: None,
            ft8_retry: now,
            rec_taps: Vec::new(),
            rec_retry: std::collections::HashMap::new(),
        }
    }

    fn lo(&self) -> f64 {
        self.sh.radio.lock().unwrap().rx_lo_hz
    }

    fn fs(&self) -> f64 {
        self.sh.fs
    }

    fn cfg(&self) -> NbCfg {
        self.sh.cfg.lock().unwrap().clone()
    }

    fn set_error(&mut self, e: Option<String>) {
        if e != self.reported {
            if let Some(m) = &e {
                self.hub.event("error", "nb", m);
            }
            self.reported = e.clone();
        }
        *self.sh.error.lock().unwrap() = e;
    }

    /// The channel NCO step and the centre it gives for a wanted centre.
    fn place(&self, want: f64) -> (u32, f64) {
        let (lo, fs) = (self.lo(), self.fs());
        let lim = fs / 2.0 - 24e3;
        let off = (want - lo).clamp(-lim, lim);
        let finc = finc_for(off, fs);
        (finc, lo + finc as i32 as f64 / 4294967296.0 * fs)
    }

    fn open_hw(&mut self) -> Result<(), NbError> {
        if self.hw.is_some() {
            return Ok(());
        }
        match (self.factory)() {
            Ok(h) => {
                let nch = h.channels();
                if nch != self.plan.nch {
                    match Plan::new(self.fs(), nch) {
                        Ok(p) => self.plan = p,
                        Err(e) => {
                            self.retry_at = Instant::now() + Duration::from_secs(3);
                            self.set_error(Some(e.clone()));
                            return Err(NbError::new(409, "busy", e));
                        }
                    }
                }
                let n = self.cfg().user_channels;
                let lost = self.sh.alloc.lock().unwrap().set_channels(user_channels(nch).into_iter().take(n));
                if !lost.is_empty() {
                    tracing::warn!("nbiq: {} owners lost their channel (the core has {nch} channels)", lost.len());
                }
                self.hw = Some(h);
                self.sh.running.store(true, Ordering::SeqCst);
                self.set_error(None);
                tracing::info!("nbiq: core opened ({nch} channels, {} FIR taps each, load {:.3})", 2 * self.plan.npairs, self.plan.load);
                self.program_overview();
                Ok(())
            }
            Err(e) => {
                self.retry_at = Instant::now() + Duration::from_secs(3);
                self.set_error(Some(e.clone()));
                Err(NbError::new(409, "busy", e))
            }
        }
    }

    fn close_hw(&mut self) {
        if self.hw.take().is_some() {
            tracing::info!("nbiq: core released");
        }
        self.sh.running.store(false, Ordering::SeqCst);
        self.sh.overview_on.store(false, Ordering::SeqCst);
        self.publish_views();
    }

    fn program_overview(&mut self) {
        let cfg = self.cfg();
        let radio = self.sh.radio.lock().unwrap().clone();
        let ok = cfg.check_centre(&radio);
        let (finc, ov) = self.place(cfg.centre_hz + self.corr);
        self.ov_centre = ov;
        let plan = &self.plan;
        let Some(hw) = self.hw.as_mut() else { return };
        match ok {
            Ok(()) => {
                hw.program(OVERVIEW_CH, plan.design(OVERVIEW_CH), cfg.src(), finc);
                self.sh.overview_on.store(true, Ordering::SeqCst);
                if self.reported.as_deref().is_some_and(|r| r.contains("overview")) {
                    self.set_error(None);
                }
            }
            Err(e) => {
                hw.disable(OVERVIEW_CH);
                self.sh.overview_on.store(false, Ordering::SeqCst);
                self.set_error(Some(e));
            }
        }
        self.publish_views();
    }

    fn session_json(&self, s: &Sess) -> Value {
        let (lo, hi) = s.cfg.rf_band();
        let (alo, ahi) = s.cfg.audio_band();
        let r = self.sh.radio.lock().unwrap().lnb_lo_hz;
        json!({
            "id": s.id,
            "client": s.client,
            "channel": s.ch,
            "config": s.cfg,
            "freq_hz": s.cfg.freq_hz,
            "downlink_hz": s.cfg.freq_hz + r,
            "mode": s.cfg.mode,
            "filter_hz": s.cfg.filter_hz,
            "agc": s.cfg.agc,
            "passband_hz": [lo, hi],
            "audio_passband_hz": [alo, ahi],
            "channel_centre_hz": s.centre - self.corr,
            "tune_hz": round(s.dsp.tune_hz(), 3),
            "recentres": s.recentres,
            "lost_samples": s.lost,
            "audio_delay_ms": round(s.dsp.delay_ms(), 2),
            "created": round(s.created, 3),
            "name": (!s.cfg.name.is_empty()).then(|| s.cfg.name.clone()),
        })
    }

    fn publish_views(&self) {
        let v: Vec<Value> = self.sess.iter().filter(|s| s.bg.is_none()).map(|s| self.session_json(s)).collect();
        // everyone learns about opened / closed / retuned sessions (nb.sessions)
        let sig: String = v
            .iter()
            .map(|s| format!("{}:{}:{}:{}:{}:{}:{};", s["id"], s["client"], s["channel"], s["freq_hz"], s["mode"], s["filter_hz"], s["name"]))
            .collect();
        let changed = {
            let mut last = self.sh.sessions_sig.lock().unwrap();
            let c = *last != sig;
            *last = sig;
            c
        };
        *self.sh.sessions.lock().unwrap() = v.clone();
        if changed {
            let m = json!({"type": "nb.sessions", "sessions": v, "channels_free": self.sh.alloc.lock().unwrap().free(),
                           "channel_table": self.sh.channels_json()});
            self.hub.broadcast(Message::Text(m.to_string().into()));
        }
        let mut f = Vec::new();
        if self.sh.overview_on.load(Ordering::SeqCst) {
            f.push(FftSrc { ch: OVERVIEW_CH as u8, fs: OVERVIEW_RATE, centre_hz: self.ov_centre - self.corr, client: None });
        }
        for s in self.sess.iter().filter(|s| s.bg.is_none()) {
            f.push(FftSrc { ch: s.ch as u8, fs: USER_RATE, centre_hz: s.centre - self.corr, client: Some(s.client) });
        }
        *self.sh.fft.lock().unwrap() = f;
    }

    fn notify(&self, client: u64, v: Value) {
        if let Some(c) = self.hub.get(client) {
            c.send_control(Message::Text(v.to_string().into()));
        }
    }

    fn notify_session(&self, s: &Sess) {
        let mut v = self.session_json(s);
        v["type"] = "nb.session".into();
        self.notify(s.client, v);
    }

    fn open(&mut self, client: u64, cfg: SessionCfg) -> Result<Value, NbError> {
        self.open_as(None, client, cfg).map(|(v, _)| v)
    }

    /// A user's session, or (`bg`: the owner) a background decoder's
    /// channel; returns the session object and its id.
    fn open_as(&mut self, bg: Option<Owner>, client: u64, cfg: SessionCfg) -> Result<(Value, u32), NbError> {
        let id = self.sh.next_id.fetch_add(1, Ordering::Relaxed);
        let owner = bg.clone().unwrap_or(Owner::Session { id });
        // the core first: it decides which channels there are
        self.open_hw()?;
        let ch = self.sh.alloc.lock().unwrap().allocate(owner.clone()).map_err(|e| NbError::new(409, "no_free_channel", e.to_string()))?;
        let nc = self.cfg();
        let (finc, centre) = self.place(cfg.rf_centre() + self.corr);
        let block = block_samples(&nc);
        let meter_every = (AUDIO_RATE as f64 / nc.meter_hz).round() as usize;
        let dsp = match ChannelDsp::new(cfg.demod_config(), cfg.freq_hz + self.corr - centre, block, meter_every) {
            Ok(d) => d,
            Err(e) => {
                self.sh.alloc.lock().unwrap().release(&owner);
                return Err(NbError::bad(e));
            }
        };
        let plan = &self.plan;
        self.hw.as_mut().unwrap().program(ch, plan.design(ch), nc.src(), finc);
        let s = Sess {
            id,
            owner,
            bg: match &bg {
                Some(Owner::Background { name }) => Some(name.clone()),
                _ => None,
            },
            client,
            ch,
            cfg,
            dsp,
            centre,
            finc,
            rp: 0,
            created: unix_time(),
            recentres: 0,
            lost: 0,
            seq_a: 0,
            seq_m: 0,
            cpu_ns: 0,
            cpu_last: 0,
            blocks: 0,
            zoom: Vec::new(),
            zoom_seq: 0,
        };
        let v = self.session_json(&s);
        match &s.owner {
            Owner::Background { name } => tracing::info!("nb: {name} on channel {ch}, {:.0} Hz {}", s.cfg.freq_hz, s.cfg.mode),
            _ => tracing::info!("nb: session {id} (client {client}) on channel {ch}, {:.0} Hz {}", s.cfg.freq_hz, s.cfg.mode),
        }
        self.sess.push(s);
        self.publish_views();
        Ok((v, id))
    }

    fn update(&mut self, id: u32, cfg: SessionCfg) -> Result<Value, NbError> {
        let k = self.sess.iter().position(|s| s.id == id).ok_or_else(|| NbError::new(404, "no_session", format!("no session {id}")))?;
        let old = self.sess[k].cfg.clone();
        if cfg.demod_config() != old.demod_config() {
            self.sess[k].dsp.set_config(cfg.demod_config()).map_err(NbError::bad)?;
        }
        self.sess[k].cfg = cfg;
        self.tune(k, false);
        let v = self.session_json(&self.sess[k]);
        self.publish_views();
        Ok(v)
    }

    /// Put session k's dial (+ the correction) where its channel and
    /// fine-tune NCO receive it: the channel's NCO moves (one FINC write,
    /// applied in the DSP where it lands) when the passband is more than
    /// `recentre_hz` from the channel centre; else only the fine tune
    /// (`corr_only`: a change of the correction; a pending channel move
    /// takes the new fine tune with it).
    fn tune(&mut self, k: usize, corr_only: bool) {
        let rc = self.cfg().recentre_hz;
        let c = self.corr;
        let want = self.sess[k].cfg.rf_centre() + c;
        let freq = self.sess[k].cfg.freq_hz + c;
        if (want - self.sess[k].centre).abs() > rc {
            let (finc, centre) = self.place(want);
            let ch = self.sess[k].ch;
            let wp = self.hw.as_mut().map(|h| h.set_finc(ch, finc)).unwrap_or(0);
            let s = &mut self.sess[k];
            let at = s.dsp.pos() + (wp.wrapping_sub(s.rp) / 4) as u64 + self.plan.fir_delay();
            s.finc = finc;
            s.centre = centre;
            s.recentres += 1;
            s.dsp.set_tune_at(at, freq - centre);
        } else if corr_only {
            let s = &mut self.sess[k];
            s.dsp.retune(freq - s.centre);
        } else {
            let s = &mut self.sess[k];
            s.dsp.set_tune(freq - s.centre);
        }
    }

    fn close(&mut self, id: u32, reason: &str) -> Result<(), NbError> {
        let k = self.sess.iter().position(|s| s.id == id).ok_or_else(|| NbError::new(404, "no_session", format!("no session {id}")))?;
        let s = self.sess.remove(k);
        self.sh.alloc.lock().unwrap().release(&s.owner);
        if let Some(h) = self.hw.as_mut() {
            h.disable(s.ch);
        }
        tracing::info!("nb: session {id} closed ({reason})");
        if reason != "client" && s.bg.is_none() {
            self.notify(s.client, json!({"type": "nb.closed", "id": id, "reason": reason}));
        }
        self.publish_views();
        Ok(())
    }

    fn close_all(&mut self, reason: &str) {
        let ids: Vec<u32> = self.sess.iter().map(|s| s.id).collect();
        for id in ids {
            let _ = self.close(id, reason);
        }
    }

    /// The source or centre of the overview changed: reprogram it, and the
    /// user channels when the AD9363 channel changed.
    fn overview(&mut self) {
        if self.hw.is_none() {
            return;
        }
        let cfg = self.cfg();
        self.program_overview();
        let plan = self.plan.clone();
        for k in 0..self.sess.len() {
            let (ch, finc) = (self.sess[k].ch, self.sess[k].finc);
            if let Some(h) = self.hw.as_mut() {
                h.program(ch, plan.design(ch), cfg.src(), finc);
            }
            let s = &mut self.sess[k];
            s.rp = 0;
            s.dsp.skip(0, &mut |_| {});
        }
        // the beacon's channel on the new input
        if let Some((ch, centre)) = self.bch.as_ref().map(|b| (b.ch, b.centre)) {
            let (finc, _) = self.place(centre);
            if let Some(h) = self.hw.as_mut() {
                h.program(ch, plan.design(ch), cfg.src(), finc);
            }
            if let Some(b) = self.bch.as_mut() {
                b.rp = 0;
            }
            self.trk.gap(0);
        }
    }

    /// The LO moved: keep every channel at its absolute frequency.
    fn radio(&mut self) {
        if self.hw.is_none() {
            return;
        }
        self.program_overview();
        let (lo, fs) = (self.lo(), self.fs());
        let mut gone = Vec::new();
        for k in 0..self.sess.len() {
            let want = self.sess[k].cfg.rf_centre() + self.corr;
            if (want - lo).abs() > fs / 2.0 - 30e3 {
                gone.push(self.sess[k].id);
                continue;
            }
            let (finc, centre) = self.place(want);
            let ch = self.sess[k].ch;
            let wp = self.hw.as_mut().map(|h| h.set_finc(ch, finc)).unwrap_or(0);
            let s = &mut self.sess[k];
            let at = s.dsp.pos() + (wp.wrapping_sub(s.rp) / 4) as u64 + self.plan.fir_delay();
            s.finc = finc;
            s.centre = centre;
            s.dsp.set_tune_at(at, s.cfg.freq_hz + self.corr - centre);
        }
        for id in gone {
            let _ = self.close(id, "radio");
        }
        for s in &self.sess {
            self.notify_session(s);
        }
        self.publish_views();
    }

    fn handle(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Open { client, cfg, reply } => {
                let _ = reply.send(self.open(client, cfg));
            }
            Cmd::Update { id, cfg, reply } => {
                let _ = reply.send(self.update(id, cfg));
            }
            Cmd::Close { id, reason, reply } => {
                let _ = reply.send(self.close(id, reason));
            }
            Cmd::ClientGone(client) => {
                let ids: Vec<u32> = self.sess.iter().filter(|s| s.client == client).map(|s| s.id).collect();
                for id in ids {
                    let _ = self.close(id, "client");
                }
            }
            Cmd::Overview => self.overview(),
            Cmd::Radio => self.radio(),
            Cmd::Beacon => {
                let c = self.sh.beacon.cfg.lock().unwrap().clone();
                let lnb = self.sh.radio.lock().unwrap().lnb_lo_hz;
                self.trk.reconfigure(c, lnb);
                self.publish_beacon(true);
            }
            Cmd::Shutdown => return false,
        }
        true
    }

    /// Read every session's new ring data and run its DSP.
    fn read_rings(&mut self) {
        let t_read = proto::mono_us();
        let read_us = crate::util::unix_us();
        let ft8 = self.ft8_tap.and_then(|id| self.sh.ft8.lock().unwrap().clone().map(|l| (id, l)));
        let recs = self.rec_taps.clone();
        let cfg = self.cfg();
        let max_ms = cfg.audio_max_ms;
        let hop = ((USER_RATE / cfg.zoom_fps).round() as usize).clamp(ZOOM_N / 2, ZOOM_N);
        let Some(hw) = self.hw.as_mut() else { return };
        for s in self.sess.iter_mut() {
            let c0 = thread_cpu_ns();
            let wp = hw.wptr(s.ch);
            let size = hw.ring_size(s.ch);
            let mut n = wp.wrapping_sub(s.rp);
            let client = self.hub.get(s.client);
            let zoom = client.as_ref().is_some_and(|c| c.is_subscribed(Stream::NbZoom));
            if !zoom {
                s.zoom.clear();
            }
            let (ch, id) = (s.ch as u8, s.id);
            let tap = ft8.as_ref().filter(|(t, _)| *t == id).map(|(_, l)| l);
            let rec = recs.iter().find(|(t, _)| *t == id).map(|(_, l)| l);
            let delay_us = (s.dsp.delay_ms() * 1000.0) as i64;
            let mut sink = |o: Out| match o {
                Out::Audio { counter, samples, gap } => {
                    if let Some(l) = tap {
                        l.push(crate::ft8d::Block { src: id, counter, samples: samples.to_vec(), read_us, delay_us });
                    }
                    if let Some(l) = rec {
                        l.push(crate::recorder::worker::Msg::Audio { src: id, counter, samples: samples.to_vec(), read_us, delay_us });
                    }
                    let msg = proto::nb_audio(ch, s.seq_a, counter, id, AUDIO_RATE, t_read, gap, samples);
                    s.seq_a = s.seq_a.wrapping_add(1);
                    s.blocks += 1;
                    if let Some(c) = &client {
                        let m = Media { msg: Bytes::from(msg), key: true, pts: Some(counter * 15 / 2), stream: NB_AUDIO_STREAM + ch as u32 };
                        c.push_nb_audio(m, 1 << 20, max_ms);
                    }
                }
                Out::Meter(m) => {
                    if let Some(l) = rec {
                        l.push(crate::recorder::worker::Msg::Meter { src: id, counter: m.counter, level_dbfs: m.level_dbfs });
                    }
                    let msg = proto::nb_meter(ch, s.seq_m, id, m.counter, m.level_dbfs, m.peak_dbfs, m.channel_dbfs, m.agc_gain_db, t_read);
                    s.seq_m = s.seq_m.wrapping_add(1);
                    if let Some(c) = &client {
                        c.send_latest_key(NB_METER_KEY, Message::Binary(Bytes::from(msg)));
                    }
                }
            };
            if n > size - 4096 {
                // overrun: skip to half a ring behind
                let keep = size / 2;
                let lost = ((n - keep) / 4) as u64;
                s.lost += lost;
                s.rp = wp.wrapping_sub(keep);
                n = keep;
                s.dsp.skip(lost, &mut sink);
            }
            while n > 0 {
                let o = s.rp & (size - 1);
                let k = n.min(size - o).min(self.buf.len() as u32);
                hw.read(s.ch, o, &mut self.buf[..k as usize]);
                self.iq.clear();
                self.iq.extend(self.buf[..k as usize].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                s.dsp.process(&self.iq, &mut sink);
                if zoom {
                    s.zoom.extend(self.iq.chunks_exact(2).map(|c| [c[0] as f32, c[1] as f32]));
                }
                s.rp = s.rp.wrapping_add(k);
                n -= k;
            }
            // zoom frames: 4096 points every `hop` samples, to the session's client
            while zoom && s.zoom.len() >= ZOOM_N {
                let db = zoom_db(&self.fft, &self.win, &s.zoom[..ZOOM_N]);
                s.zoom.drain(..hop);
                let (seq, centre, t) = (s.zoom_seq, s.centre - self.corr, crate::util::unix_us());
                s.zoom_seq = s.zoom_seq.wrapping_add(1);
                self.hub.publish_spectrum_to(s.client, Stream::NbZoom, |o| {
                    proto::spectrum(0x10 + ch, seq, t, centre, USER_RATE / ZOOM_N as f64, 1, 0, &db, o.bins, o.fmt)
                });
            }
            s.cpu_ns += thread_cpu_ns() - c0;
        }
    }

    fn ft8_wants_channel(&self) -> bool {
        let l = self.sh.ft8.lock().unwrap().clone();
        let rec = self.sh.recorders.lock().unwrap().iter().any(|r| r.want.lock().unwrap().is_some());
        rec || l.is_some_and(|l| matches!(*l.want.lock().unwrap(), Some(crate::ft8d::Want::Channel(_))))
    }

    /// Give each recorder channel its own channel (opened, retuned, closed
    /// here; retried every 3 s while none is free), as [`Self::ft8_sync`].
    fn rec_sync(&mut self) {
        use crate::ft8d::LinkState;
        let links = self.sh.recorders.lock().unwrap().clone();
        let mut taps = Vec::new();
        // channels of recorders that went
        let names: Vec<String> = links.iter().filter(|l| l.want.lock().unwrap().is_some()).map(|l| l.owner()).collect();
        let stale: Vec<u32> = self.sess.iter().filter(|s| s.bg.as_deref().is_some_and(|n| n.starts_with("rec:") && !names.iter().any(|m| m == n))).map(|s| s.id).collect();
        for id in stale {
            let _ = self.close(id, "recorder");
        }
        for link in links {
            let name = link.owner();
            let want = link.want.lock().unwrap().clone();
            let Some(cfg) = want else { continue };
            let mut st = LinkState::default();
            let k = self.sess.iter().position(|s| s.bg.as_deref() == Some(name.as_str()));
            let retry = self.rec_retry.get(&name).copied().unwrap_or_else(Instant::now);
            let r = match k {
                Some(k) if self.sess[k].cfg == cfg => Ok(self.sess[k].id),
                Some(k) => {
                    let id = self.sess[k].id;
                    let r = self.ft8_check(&cfg).and_then(|_| self.update(id, cfg.clone()));
                    if r.is_err() {
                        let _ = self.close(id, "recorder");
                    }
                    r.map(|_| id)
                }
                None if self.hw.is_some() && Instant::now() >= retry => self
                    .ft8_check(&cfg)
                    .and_then(|_| self.open_as(Some(Owner::Background { name: name.clone() }), 0, cfg.clone()))
                    .map(|(_, id)| id),
                None => Err(link.state.lock().unwrap().error.clone().map(NbError::bad).unwrap_or_else(|| NbError::bad("waiting for the narrowband core"))),
            };
            match r {
                Ok(id) => {
                    st.channel = self.sess.iter().find(|s| s.id == id).map(|s| s.ch);
                    st.session = Some(id);
                    taps.push((id, link.clone()));
                }
                Err(e) => {
                    if Instant::now() >= retry {
                        self.rec_retry.insert(name.clone(), Instant::now() + Duration::from_secs(3));
                    }
                    st.error = Some(e.message);
                }
            }
            *link.state.lock().unwrap() = st;
        }
        self.rec_taps = taps;
    }

    fn ft8_check(&self, cfg: &SessionCfg) -> Result<(), NbError> {
        let r = self.sh.radio.lock().unwrap().clone();
        cfg.validate(self.cfg().centre_hz, r.rx_lo_hz, r.adc_rate_hz).map_err(NbError::bad)
    }

    /// Give the FT8 decoder what it wants: its own channel (opened,
    /// retuned, closed here; retried every 3 s while none is free), or the
    /// audio of a user's USB session at its dial.
    fn ft8_sync(&mut self) {
        use crate::ft8d::{LinkState, Want};
        let Some(link) = self.sh.ft8.lock().unwrap().clone() else { return };
        let want = link.want.lock().unwrap().clone();
        let mut st = LinkState::default();
        let bg = self.sess.iter().position(|s| s.bg.as_deref() == Some("ft8"));
        match want {
            Some(Want::Channel(cfg)) => {
                let r = match bg {
                    Some(k) if self.sess[k].cfg == cfg => Ok(self.sess[k].id),
                    Some(k) => {
                        // retuned (or re-filtered): in place, or closed if it does not fit
                        let id = self.sess[k].id;
                        let r = self.ft8_check(&cfg).and_then(|_| self.update(id, cfg.clone()));
                        if r.is_err() {
                            let _ = self.close(id, "ft8");
                        }
                        r.map(|_| id)
                    }
                    None if self.hw.is_some() && Instant::now() >= self.ft8_retry => self
                        .ft8_check(&cfg)
                        .and_then(|_| self.open_as(Some(Owner::Background { name: "ft8".into() }), 0, cfg.clone()))
                        .map(|(_, id)| id),
                    None => Err(link.state.lock().unwrap().error.clone().map(NbError::bad).unwrap_or_else(|| NbError::bad("waiting for the narrowband core"))),
                };
                match r {
                    Ok(id) => {
                        st.channel = self.sess.iter().find(|s| s.id == id).map(|s| s.ch);
                        st.session = Some(id);
                        self.ft8_tap = Some(id);
                    }
                    Err(e) => {
                        if Instant::now() >= self.ft8_retry {
                            self.ft8_retry = Instant::now() + Duration::from_secs(3);
                        }
                        st.error = Some(e.message);
                        self.ft8_tap = None;
                    }
                }
            }
            other => {
                if let Some(k) = bg {
                    let id = self.sess[k].id;
                    let _ = self.close(id, "ft8");
                }
                self.ft8_tap = match other {
                    Some(Want::Session { freq_hz }) => {
                        self.sess.iter().find(|s| s.bg.is_none() && s.cfg.mode == "usb" && (s.cfg.freq_hz - freq_hz).abs() < 1.0).map(|s| s.id)
                    }
                    _ => None,
                };
                st.session = self.ft8_tap;
                st.channel = self.ft8_tap.and_then(|id| self.sess.iter().find(|s| s.id == id)).map(|s| s.ch);
            }
        }
        *link.state.lock().unwrap() = st;
    }

    /// The beacon's channel: opened (a background owner, like the FT8
    /// decoder's) while the lock is enabled, moved when the estimate
    /// leaves it or the LO moved, closed when disabled; retried every 3 s
    /// while no channel is free.
    fn beacon_sync(&mut self) {
        let enabled = self.trk.cfg.enabled;
        let owner = Owner::Background { name: BEACON_OWNER.into() };
        if !enabled || self.hw.is_none() {
            if let Some(b) = self.bch.take() {
                self.sh.alloc.lock().unwrap().release(&owner);
                if let Some(h) = self.hw.as_mut() {
                    h.disable(b.ch);
                }
                self.trk.channel_closed();
                tracing::info!("nb: beacon lock off channel {}", b.ch);
                self.publish_views();
            }
            return;
        }
        let now = Instant::now();
        let lo = self.lo();
        let want = self.trk.wanted_centre(now, self.bch.as_ref().filter(|b| b.lo == lo).map(|b| b.centre));
        if let Some(b) = self.bch.as_ref() {
            if b.lo == lo && b.centre == want {
                return;
            }
        }
        let (lim, fs) = (self.fs() / 2.0 - 30e3, self.fs());
        if (want - lo).abs() > lim {
            self.trk.error = Some(format!("the beacon ({:.0} Hz) is outside the receive band (LO {:.0} Hz +- {:.0} Hz)", want, lo, fs / 2.0));
            if let Some(b) = self.bch.take() {
                self.sh.alloc.lock().unwrap().release(&owner);
                if let Some(h) = self.hw.as_mut() {
                    h.disable(b.ch);
                }
                self.trk.channel_closed();
            }
            return;
        }
        let (finc, centre) = self.place(want);
        match self.bch.as_mut() {
            Some(b) => {
                // move it: one FINC write; the analysis starts anew after it
                if let Some(h) = self.hw.as_mut() {
                    h.set_finc(b.ch, finc);
                }
                b.centre = want;
                b.lo = lo;
                let ch = b.ch;
                self.trk.channel_moved(ch, centre, now);
                tracing::info!("nb: beacon channel {ch} moved to {centre:.0} Hz");
            }
            None => {
                if now < self.bcn_retry {
                    return;
                }
                let ch = match self.sh.alloc.lock().unwrap().allocate(owner) {
                    Ok(c) => c,
                    Err(e) => {
                        self.trk.error = Some(e.to_string());
                        self.bcn_retry = now + Duration::from_secs(3);
                        return;
                    }
                };
                let plan = &self.plan;
                let src = self.cfg().src();
                if let Some(h) = self.hw.as_mut() {
                    h.program(ch, plan.design(ch), src, finc);
                }
                self.trk.error = None;
                self.bch = Some(BeaconCh { ch, centre: want, rp: 0, lo });
                self.trk.channel_moved(ch, centre, now);
                tracing::info!("nb: beacon lock on channel {ch}, {centre:.0} Hz");
                self.publish_views();
            }
        }
    }

    /// Read the beacon channel's ring into the tracker.
    fn read_beacon(&mut self) {
        let Some(b) = self.bch.as_mut() else { return };
        let Some(hw) = self.hw.as_mut() else { return };
        let now = Instant::now();
        let wp = hw.wptr(b.ch);
        let size = hw.ring_size(b.ch);
        let mut n = wp.wrapping_sub(b.rp);
        if n > size - 4096 {
            let keep = size / 2;
            self.trk.gap(((n - keep) / 4) as u64);
            b.rp = wp.wrapping_sub(keep);
            n = keep;
        }
        while n > 0 {
            let o = b.rp & (size - 1);
            let k = n.min(size - o).min(self.buf.len() as u32);
            hw.read(b.ch, o, &mut self.buf[..k as usize]);
            self.iq.clear();
            self.iq.extend(self.buf[..k as usize].chunks_exact(2).map(|x| i16::from_le_bytes([x[0], x[1]])));
            self.trk.feed(&self.iq, now);
            b.rp = b.rp.wrapping_add(k);
            n -= k;
        }
    }

    /// One step of the correction (every period, and every 200 ms while
    /// the core is closed): the loop's ramp (towards 0 while the lock is
    /// off), then every channel follows it.
    fn apply_correction(&mut self) {
        let now = Instant::now();
        let t = self.trk.t(now);
        // nothing receives: the correction may change at once
        // (no user session, no DATV slot, no recorder in an over: a
        // background decoder's channel may lose a slot to the jump)
        let recording = self.rec_taps.iter().any(|(_, l)| l.recording.load(Ordering::Relaxed));
        let may_jump = !self.sess.iter().any(|s| s.bg.is_none()) && !self.sh.beacon.rx_any_running() && !recording;
        let want = if self.trk.cfg.enabled && self.bch.is_some() { None } else if self.trk.cfg.enabled { Some(self.trk.lp.applied) } else { Some(0.0) };
        let c = self.trk.lp.tick(t, want, may_jump);
        self.sh.beacon.set_correction(c);
        if c != self.corr {
            self.corr = c;
            for k in 0..self.sess.len() {
                self.tune(k, true);
            }
            // the overview follows (display only: 20 Hz is a seventh of a bin)
            let cfg = self.cfg();
            if self.hw.is_some() && self.sh.overview_on.load(Ordering::SeqCst) && (self.ov_centre - (cfg.centre_hz + c)).abs() > 20.0 {
                let (finc, ov) = self.place(cfg.centre_hz + c);
                self.ov_centre = ov;
                if let Some(h) = self.hw.as_mut() {
                    h.set_finc(OVERVIEW_CH, finc);
                }
            }
        }
        self.publish_beacon(false);
    }

    /// The beacon status: into the shared state and to the `beacon`
    /// subscribers, once a second (`force`: now).
    fn publish_beacon(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now < self.bcn_status_at {
            return;
        }
        self.bcn_status_at = now + Duration::from_secs(1);
        let v = self.trk.status(&self.sh.beacon, now);
        *self.sh.beacon.status.lock().unwrap() = v.clone();
        let mut m = v;
        m["type"] = "beacon.status".into();
        self.hub.publish_latest(Stream::Beacon, Message::Text(m.to_string().into()));
    }

    fn stats(&mut self) {
        let now = Instant::now();
        let dt = (now - self.stats_at).as_secs_f64();
        if dt < 1.0 {
            return;
        }
        self.stats_at = now;
        let cpu = thread_cpu_ns();
        let total = (cpu - self.cpu_last) as f64 / 1e9 / dt * 100.0;
        self.cpu_last = cpu;
        let mut drops = Vec::new();
        if let Some(h) = self.hw.as_mut() {
            for c in 0..h.channels() {
                drops.push(h.drops(c));
            }
        }
        let sess: Vec<Value> = self
            .sess
            .iter_mut()
            .map(|s| {
                let pct = (s.cpu_ns - s.cpu_last) as f64 / 1e9 / dt * 100.0;
                s.cpu_last = s.cpu_ns;
                json!({"id": s.id, "channel": s.ch, "cpu_pct": round(pct, 2), "lost_samples": s.lost, "audio_blocks": s.blocks, "recentres": s.recentres,
                       "background": s.bg.is_some(), "owner": s.bg})
            })
            .collect();
        let plan_load = self.plan.load;
        *self.sh.stats.lock().unwrap() = json!({
            "cpu_pct": round(total, 2),
            "periods_per_s": round(self.periods as f64 / dt, 1),
            "sessions": sess,
            "core_drops": drops,
            "fir_load": round(plan_load, 3),
            "fir_taps": 2 * self.plan.npairs,
        });
        self.periods = 0;
        // the session views carry tune / lost counters
        self.publish_views();
    }

    fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        loop {
            // commands: wait for them while the core is closed
            if self.hw.is_none() {
                self.apply_correction();
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(c) => {
                        if !self.handle(c) {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let mut quit = false;
            while let Ok(c) = rx.try_recv() {
                if !self.handle(c) {
                    quit = true;
                    break;
                }
            }
            if quit {
                break;
            }
            // own the core while it is needed
            let need = !self.sess.is_empty() || self.hub.count(Stream::NbSpectrum) > 0 || self.ft8_wants_channel() || self.trk.cfg.enabled;
            if need {
                self.idle_since = None;
                if self.hw.is_none() && Instant::now() >= self.retry_at {
                    let _ = self.open_hw();
                }
            } else if self.hw.is_some() {
                let since = *self.idle_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs_f64() >= self.cfg().linger_s {
                    self.close_hw();
                }
            }
            self.ft8_sync();
            self.beacon_sync();
            self.rec_sync();
            let Some(hw) = self.hw.as_mut() else { continue };
            if let Err(e) = hw.wait(Duration::from_millis(500)) {
                self.set_error(Some(format!("nbiq: {e}")));
                self.close_all("error");
                self.close_hw();
                self.retry_at = Instant::now() + Duration::from_secs(3);
                continue;
            }
            self.periods += 1;
            self.read_beacon();
            self.apply_correction();
            self.read_rings();
            self.stats();
        }
        self.close_all("shutdown");
        self.close_hw();
    }
}
