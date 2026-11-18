//! The DATV transmit slot: one std thread that owns the TX core while the
//! slot is armed or on air, the state machine (off / armed / on air) with
//! its confirmation step, heartbeat watchdog and hard timeout, and the
//! pipeline that turns the uplink's access units into a constant-rate TS
//! (the muxer at exactly the channel capacity), BBFRAMEs and DMA frames,
//! paced so that only a few frames wait for air.

use super::driver::{TxHw, TxRegs};
use super::plan::{KeyBudget, Plan};
use super::uplink::{Timeline, Uplink};
use crate::config::{TxCfg, TxConfig, TX_ATTEN_MAX};
use crate::hub::{Hub, Stream, TX_STATUS_KEY};
use crate::radio::{Radio, TxRf};
use crate::rx::tspath::TsPath;
use crate::util::{num, round, unix_time};
use axum::extract::ws::Message;
use plutosat_dsp::bbframe::BbFramer;
use plutosat_dsp::dvbs2::tx::{dma_frame, TxParams, TxSetup};
use plutosat_dsp::mpegts::{Codec, MuxConfig, Muxer};
use plutosat_dsp::TS_LEN;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Opens the transmitter core (board: UIO; tests / sim: the fake core).
pub type TxFactory = Arc<dyn Fn() -> Result<Box<dyn TxHw>, String> + Send + Sync>;

pub const STATUS_PERIOD: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxState {
    Off,
    Armed,
    OnAir,
}

impl TxState {
    pub fn as_str(self) -> &'static str {
        match self {
            TxState::Off => "off",
            TxState::Armed => "armed",
            TxState::OnAir => "on_air",
        }
    }
}

/// An error of a TX request: HTTP status, code, text.
#[derive(Debug, Clone, PartialEq)]
pub struct TxError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl TxError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> TxError {
        TxError { status, code, message: message.into() }
    }
}

/// Who controls the slot and since when.
#[derive(Debug, Clone, Default)]
pub struct Control {
    pub controller: Option<u64>,
    /// The confirmation token of the arm (needed to go on air).
    pub nonce: Option<String>,
    pub armed_at: Option<Instant>,
    pub on_air_since: Option<Instant>,
    /// Why the slot last went off (or armed).
    pub reason: String,
}

/// What the API reads of the slot.
pub struct TxShared {
    pub slot: u8,
    pub available: bool,
    pub fs: f64,
    pub cfg: Mutex<TxCfg>,
    pub state: Mutex<TxState>,
    pub ctrl: Mutex<Control>,
    /// Last heartbeat of the controller ([`crate::proto::mono_us`]).
    pub heartbeat_us: AtomicI64,
    pub status: Mutex<Value>,
    pub uplink: Mutex<Uplink>,
    /// The latest `tx.media` (preview), JSON text.
    pub media: Arc<Mutex<String>>,
    pub epoch: Arc<AtomicU32>,
    /// The plan of the current configuration.
    pub plan: Mutex<Value>,
    pub error: Mutex<Option<String>>,
}

impl TxShared {
    pub fn state(&self) -> TxState {
        *self.state.lock().unwrap()
    }

    pub fn controller(&self) -> Option<u64> {
        self.ctrl.lock().unwrap().controller
    }

    pub fn config(&self) -> TxConfig {
        self.cfg.lock().unwrap().tx.clone()
    }

    /// The key-frame budget the next transmission would start with (the
    /// configuration and the uplink's measurement).
    pub fn next_budget(&self, c: &TxConfig) -> KeyBudget {
        let u = self.uplink.lock().unwrap();
        KeyBudget::for_config(c, u.decl.video.as_ref().map(|v| v.0).or(u.keys.codec()), u.keys.measure())
    }

    /// The plan the next transmission would use.
    pub fn next_plan(&self, c: &TxConfig) -> Result<Plan, String> {
        Plan::build(c, self.fs, self.next_budget(c))
    }

    /// The slot object of the API.
    pub fn json(&self) -> Value {
        let c = self.ctrl.lock().unwrap().clone();
        json!({
            "slot": self.slot, "available": self.available, "state": self.state().as_str(),
            "controller": c.controller, "reason": c.reason,
            "config": self.config(),
            "limits": {"band_min_hz": self.cfg.lock().unwrap().band_min_hz, "band_max_hz": self.cfg.lock().unwrap().band_max_hz,
                       "atten_max_db": TX_ATTEN_MAX, "sym_rates": crate::config::TX_SYM_RATES},
            "plan": self.plan.lock().unwrap().clone(),
            "power": super::power::power_json(&self.config(), self.fs, self.config().atten_db, self.config().carrier_only),
            "status": self.status.lock().unwrap().clone(),
        })
    }
}

enum Cmd {
    Arm { client: u64, force: bool, reply: tokio::sync::oneshot::Sender<Result<Value, TxError>> },
    OnAir { client: u64, confirm: String, reply: tokio::sync::oneshot::Sender<Result<(), TxError>> },
    Release { client: u64, reply: tokio::sync::oneshot::Sender<Result<(), TxError>> },
    Off { reason: String, reply: Option<tokio::sync::oneshot::Sender<()>> },
    Config { reply: tokio::sync::oneshot::Sender<Result<(), TxError>> },
    Shutdown,
}

pub struct TxSlot {
    pub shared: Arc<TxShared>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn gone() -> TxError {
    TxError::new(503, "unavailable", "transmitter thread gone")
}

impl TxSlot {
    pub fn new(slot: u8, cfg: TxCfg, fs: f64, hub: Arc<Hub>, radio: Arc<dyn Radio>, factory: Option<TxFactory>) -> TxSlot {
        let available = factory.is_some() && cfg.enabled;
        let plan = Plan::new(&cfg.tx, fs).map(|p| p.json()).unwrap_or(Value::Null);
        let shared = Arc::new(TxShared {
            slot,
            available,
            fs,
            cfg: Mutex::new(cfg),
            state: Mutex::new(TxState::Off),
            ctrl: Mutex::new(Control::default()),
            heartbeat_us: AtomicI64::new(0),
            status: Mutex::new(Value::Null),
            uplink: Mutex::new(Uplink::new()),
            media: Arc::new(Mutex::new(String::new())),
            epoch: Arc::new(AtomicU32::new(0)),
            plan: Mutex::new(plan),
            error: Mutex::new(None),
        });
        *shared.status.lock().unwrap() = off_status(&shared);
        let (tx, thread) = match factory.filter(|_| available) {
            Some(f) => {
                let (tx, rx) = mpsc::channel();
                let sh = shared.clone();
                let t = std::thread::Builder::new()
                    .name(format!("tx{slot}"))
                    .spawn(move || thread_main(sh, hub, radio, f, rx))
                    .expect("spawn tx thread");
                (Some(tx), Some(t))
            }
            None => (None, None),
        };
        TxSlot { shared, tx: Mutex::new(tx), thread: Mutex::new(thread) }
    }

    fn send(&self, c: Cmd) -> Result<(), TxError> {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.send(c).map_err(|_| gone()),
            None if !self.shared.cfg.lock().unwrap().enabled => Err(TxError::new(
                409,
                "unavailable",
                format!("tx{}: DATV transmit is disabled on this station ([tx] enabled = false in the daemon's config file)", self.shared.slot),
            )),
            None => Err(TxError::new(409, "unavailable", format!("tx{} is not available (no dvbs2-tx core in this bitstream)", self.shared.slot))),
        }
    }

    /// Arm for client `client`: opens the core, returns the confirmation
    /// object (`nonce` and the summary to show).
    pub async fn arm(&self, client: u64, force: bool) -> Result<Value, TxError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Arm { client, force, reply: t })?;
        r.await.map_err(|_| gone())?
    }

    pub async fn on_air(&self, client: u64, confirm: String) -> Result<(), TxError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::OnAir { client, confirm, reply: t })?;
        r.await.map_err(|_| gone())?
    }

    pub async fn release(&self, client: u64) -> Result<(), TxError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Release { client, reply: t })?;
        r.await.map_err(|_| gone())?
    }

    /// Off (any admin, or the watchdogs).
    pub async fn off(&self, reason: &str) -> Result<(), TxError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Off { reason: reason.into(), reply: Some(t) })?;
        r.await.map_err(|_| gone())
    }

    /// Off without waiting (a connection went away).
    pub fn off_nowait(&self, reason: &str) {
        let _ = self.send(Cmd::Off { reason: reason.into(), reply: None });
    }

    /// A WebSocket connection closed: if it controlled the slot, TX stops.
    pub fn client_gone(&self, client: u64) {
        if self.shared.controller() == Some(client) {
            self.off_nowait("disconnected");
        }
    }

    pub fn heartbeat(&self, client: u64) -> bool {
        if self.shared.controller() == Some(client) {
            self.shared.heartbeat_us.store(crate::proto::mono_us(), Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// A new configuration (validated by the caller): stored, and applied
    /// to an armed / on-air slot (frequency, offset, attenuation live; the
    /// rest restarts the core and the muxer, staying on air).
    pub async fn configure(&self, cfg: TxConfig) -> Result<(), TxError> {
        Plan::new(&cfg, self.shared.fs).map_err(|e| TxError::new(400, "invalid", e))?;
        let plan = self.shared.next_plan(&cfg).map_err(|e| TxError::new(400, "invalid", e))?;
        self.shared.cfg.lock().unwrap().tx = cfg;
        *self.shared.plan.lock().unwrap() = plan.json();
        if !self.shared.available {
            return Ok(());
        }
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Config { reply: t })?;
        r.await.map_err(|_| gone())?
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

impl Drop for TxSlot {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn off_status(sh: &TxShared) -> Value {
    let c = sh.ctrl.lock().unwrap().clone();
    json!({"type": "tx.status", "slot": sh.slot, "time": round(unix_time(), 3), "available": sh.available,
           "state": sh.state().as_str(), "controller": c.controller, "reason": c.reason, "arm_expires_in_s": null,
           "error": sh.error.lock().unwrap().clone(), "keyframe": keyframe_status(sh, None), "power": null})
}

/// `tx.status.keyframe`: the budget in force (`in_force`: the running
/// pipeline's plan; else the next transmission's), the one the next
/// transmission would start with, and the uplink's measurement.
fn keyframe_status(sh: &TxShared, in_force: Option<&Plan>) -> Value {
    let c = sh.config();
    let next = sh.next_plan(&c).ok();
    let cur = in_force.or(next.as_ref());
    let measured = sh.uplink.lock().unwrap().keys.json();
    let f = |p: Option<&Plan>, k: &str| match p {
        Some(p) if k == "frames" => json!(round(p.keyframe_frames, 2)),
        Some(p) if k == "ms" => json!(round(p.keyframe_ms, 1)),
        Some(p) => json!(p.key_budget.source()),
        None => Value::Null,
    };
    json!({
        "mode": c.keyframe_mode,
        "source": f(cur, "source"), "frames": f(cur, "frames"), "ms": f(cur, "ms"),
        "delay_ms": cur.map(|p| round(p.delay_ms, 1)), "queue_max_ms": cur.map(|p| round(p.queue_max_ms, 1)),
        "next": {"source": f(next.as_ref(), "source"), "frames": f(next.as_ref(), "frames"), "ms": f(next.as_ref(), "ms"),
                 "delay_ms": next.as_ref().map(|p| round(p.delay_ms, 1))},
        "measured": measured,
    })
}

fn thread_cpu_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// TX parameters of a configuration.
pub fn tx_params(c: &TxConfig, fs: f64) -> Result<(TxParams, TxSetup), String> {
    let (_, sr) = crate::config::tx_sym_rate(c.sym_rate, fs)?;
    let p = TxParams { sym_rate: sr, fs, modcod: c.modcod(), pilots: c.pilots, rolloff: c.rolloff, gold: c.gold, offset_hz: c.offset_hz };
    let s = p.setup().map_err(|e| e.0)?;
    Ok((p, s))
}

fn codec(name: &str) -> Codec {
    super::uplink::codec_of_name(name).unwrap_or(Codec::H265)
}

/// Statistics of a pipeline (cumulative).
#[derive(Debug, Clone, Copy, Default)]
pub struct PipeStats {
    pub frames_built: u64,
    pub ts_packets: u64,
    pub null_packets: u64,
    pub video_aus: u64,
    pub audio_pes: u64,
    pub video_es_bytes: u64,
    pub audio_es_bytes: u64,
    pub late_aus: u64,
    pub late_video: u64,
    pub skipped_packets: u64,
    pub queue_wait_us_sum: i64,
    pub queue_wait_us_max: i64,
    pub queue_waits: u64,
    pub air_wait_us_sum: i64,
    pub air_waits: u64,
}

/// TS -> BBFRAMEs -> DMA for one configuration (rebuilt when it changes).
pub struct Pipeline {
    pub plan: Plan,
    pub params: TxParams,
    pub setup: TxSetup,
    pub mux: Muxer,
    framer: BbFramer,
    ts: Vec<u8>,
    ts_pos: usize,
    frame: Vec<u8>,
    pending: Option<Vec<u8>>,
    df_bytes: usize,
    pkt_s: f64,
    /// Mux clock 0 (daemon monotonic µs).
    pub t0_us: i64,
    base: TxRegs,
    last_dummy: u32,
    skip_acc: f64,
    submitted: u64,
    builds: VecDeque<(u64, i64)>,
    pub stats: PipeStats,
    pub codecs: (Codec, Codec),
    pub decl_version: u64,
}

impl Pipeline {
    /// A new transmission (a new TS): the key-frame budget is fixed here,
    /// from the configuration and the uplink's measurement so far (it
    /// sets the delay, DTS - capture, which must not change within a TS).
    pub fn new(cfg: &TxConfig, fs: f64, uplink: &Uplink, t0_us: i64, base: TxRegs) -> Result<Pipeline, String> {
        let video = uplink.decl.video.as_ref().map(|v| v.0).or(uplink.keys.codec());
        let plan = Plan::build(cfg, fs, KeyBudget::for_config(cfg, video, uplink.keys.measure()))?;
        let (params, setup) = tx_params(cfg, fs)?;
        let (vc, ac, ch) = uplink.codecs(codec(&cfg.video_codec), codec(&cfg.audio_codec));
        let cs = cfg.callsign.trim().to_string();
        let mut mux = Muxer::new(MuxConfig {
            rate_bps: plan.capacity_bps,
            video: Some((0x100, vc)),
            audio: Some((0x101, ac)),
            psi_interval_ms: plan.psi_interval_ms,
            sdt_interval_ms: plan.sdt_interval_ms,
            pcr_interval_ms: plan.pcr_interval_ms,
            delay_ms: plan.delay_ms,
            service: Some((cs.clone(), cs)),
            audio_channels: ch,
            ..Default::default()
        });
        mux.set_ts_offset(0);
        let framer = BbFramer::new(params.modcod, params.rolloff);
        let df_bytes = framer.data_field_bytes();
        Ok(Pipeline {
            pkt_s: (TS_LEN * 8) as f64 / plan.capacity_bps,
            frame: vec![0u8; framer.frame_bytes()],
            framer,
            ts: Vec::with_capacity(1 << 16),
            ts_pos: 0,
            pending: None,
            df_bytes,
            t0_us,
            last_dummy: base.dummy_frames,
            base,
            skip_acc: 0.0,
            submitted: 0,
            builds: VecDeque::new(),
            stats: PipeStats::default(),
            codecs: (vc, ac),
            decl_version: uplink.decl_version,
            mux,
            plan,
            params,
            setup,
        })
    }

    /// The timeline for the uplink.
    pub fn timeline(&self) -> Timeline {
        Timeline { t0_us: self.t0_us, delay_us: (self.plan.delay_ms * 1e3) as i64 }
    }

    /// Frames started on air (or rejected by the core) since the start.
    fn started(&self, st: &TxRegs) -> u64 {
        st.data_frames.wrapping_sub(self.base.data_frames) as u64
            + st.len_errors.wrapping_sub(self.base.len_errors) as u64
            + st.hdr_errors.wrapping_sub(self.base.hdr_errors) as u64
    }

    /// BBFRAMEs submitted that have not started on air.
    pub fn in_flight(&self, st: &TxRegs) -> u64 {
        self.submitted.saturating_sub(self.started(st))
    }

    /// Feed the muxer from the uplink and produce `need` more TS bytes.
    fn produce(&mut self, uplink: &Mutex<Uplink>, now_us: i64, need: usize, preview: &mut Option<&mut TsPath>) {
        {
            let mut u = uplink.lock().unwrap();
            while self.mux.queued_bytes() < self.df_bytes {
                let Some(it) = u.pop(now_us) else { break };
                let wait = now_us - it.arrival_us;
                self.stats.queue_wait_us_sum += wait;
                self.stats.queue_wait_us_max = self.stats.queue_wait_us_max.max(wait);
                self.stats.queue_waits += 1;
                if it.video {
                    self.stats.video_aus += 1;
                    self.stats.video_es_bytes += it.data.len() as u64;
                    self.mux.push_video(&it.data, it.pts90, None, it.key);
                } else {
                    self.stats.audio_pes += 1;
                    self.stats.audio_es_bytes += it.data.len() as u64;
                    self.mux.push_audio(&it.data, it.pts90);
                }
            }
            u.mux_backlog = self.mux.queued_bytes();
        }
        let n = need.div_ceil(TS_LEN);
        let start = self.ts.len();
        let nulls = self.mux.nulls;
        self.mux.fill(n, &mut self.ts);
        self.stats.ts_packets += n as u64;
        self.stats.null_packets += self.mux.nulls - nulls;
        // late: the last packet of the AU left after its DTS
        self.stats.late_video = self.mux.late_video;
        self.stats.late_aus = self.mux.late_video + self.mux.late_audio;
        if let Some(p) = preview.as_mut() {
            for pk in self.ts[start..].chunks_exact(TS_LEN) {
                p.packet(pk);
            }
            p.flush();
        }
    }

    /// One pass: follow the core's counters, keep `max_queued` frames
    /// waiting for air.
    pub fn step(&mut self, hw: &mut dyn TxHw, uplink: &Mutex<Uplink>, now_us: i64, mut preview: Option<&mut TsPath>) -> Result<TxRegs, String> {
        let st = hw.status();
        let started = self.started(&st);
        while let Some(&(i, t)) = self.builds.front() {
            if i >= started {
                break;
            }
            self.builds.pop_front();
            self.stats.air_wait_us_sum += now_us - t;
            self.stats.air_waits += 1;
        }
        // dummy PLFRAMEs: the air time went on without TS; the mux clock follows
        let d = st.dummy_frames.wrapping_sub(self.last_dummy);
        self.last_dummy = st.dummy_frames;
        if d > 0 && d < 1 << 30 {
            self.skip_acc += d as f64 * self.plan.dummy_frame_s / self.pkt_s;
            let n = self.skip_acc.floor();
            self.skip_acc -= n;
            self.mux.skip_packets(n as u64);
            self.stats.skipped_packets += n as u64;
        }
        loop {
            if self.submitted.saturating_sub(started) >= self.plan.max_queued as u64 {
                break;
            }
            if self.pending.is_none() {
                let have = self.ts.len() - self.ts_pos + self.framer.pending_bytes();
                if have < self.df_bytes {
                    self.produce(uplink, now_us, self.df_bytes - have, &mut preview);
                }
                let (ts, pos) = (&self.ts, &mut self.ts_pos);
                let dfl = self.framer.build(
                    |p| {
                        if ts.len() - *pos < TS_LEN {
                            return false;
                        }
                        p.copy_from_slice(&ts[*pos..*pos + TS_LEN]);
                        *pos += TS_LEN;
                        true
                    },
                    &mut self.frame,
                );
                if dfl == 0 {
                    break;
                }
                if self.ts_pos > 1 << 15 {
                    self.ts.drain(..self.ts_pos);
                    self.ts_pos = 0;
                }
                self.pending = Some(dma_frame(self.params.modcod, self.params.pilots, &self.frame));
                self.stats.frames_built += 1;
            }
            if !hw.send(self.pending.as_ref().unwrap())? {
                break;
            }
            self.pending = None;
            self.builds.push_back((self.submitted, now_us));
            self.submitted += 1;
        }
        Ok(st)
    }
}

/// Counter snapshot for the 1 s rates.
#[derive(Default, Clone, Copy)]
struct Snap {
    t: Option<Instant>,
    ts: u64,
    nulls: u64,
    vbytes: u64,
    abytes: u64,
    inbytes: u64,
    data: u32,
}

struct Rates {
    ts_bps: f64,
    useful_bps: f64,
    video_bps: f64,
    audio_bps: f64,
    in_bps: f64,
    frame_rate: f64,
}

/// The slot thread's state while armed / on air.
struct Run {
    hw: Box<dyn TxHw>,
    pipe: Option<Pipeline>,
    preview: Option<TsPath>,
    carrier_only: bool,
}

struct Thread {
    sh: Arc<TxShared>,
    hub: Arc<Hub>,
    radio: Arc<dyn Radio>,
    factory: TxFactory,
    run: Option<Run>,
    next_status: Instant,
    snap: Snap,
    rates: Rates,
    cpu: (u64, Instant, f64),
    last_regs: TxRegs,
}

fn thread_main(sh: Arc<TxShared>, hub: Arc<Hub>, radio: Arc<dyn Radio>, factory: TxFactory, rx: mpsc::Receiver<Cmd>) {
    let mut t = Thread {
        sh,
        hub,
        radio,
        factory,
        run: None,
        next_status: Instant::now(),
        snap: Snap::default(),
        rates: Rates { ts_bps: 0.0, useful_bps: 0.0, video_bps: 0.0, audio_bps: 0.0, in_bps: 0.0, frame_rate: 0.0 },
        cpu: (thread_cpu_ns(), Instant::now(), 0.0),
        last_regs: TxRegs::default(),
    };
    loop {
        let timeout = match t.sh.state() {
            TxState::OnAir => t.poll_interval(),
            TxState::Armed => Duration::from_millis(50),
            TxState::Off => Duration::from_millis(200),
        };
        match rx.recv_timeout(timeout) {
            Ok(Cmd::Arm { client, force, reply }) => {
                let _ = reply.send(t.arm(client, force));
            }
            Ok(Cmd::OnAir { client, confirm, reply }) => {
                let _ = reply.send(t.go_on_air(client, &confirm));
            }
            Ok(Cmd::Release { client, reply }) => {
                let _ = reply.send(t.release(client));
            }
            Ok(Cmd::Off { reason, reply }) => {
                t.off(&reason);
                if let Some(r) = reply {
                    let _ = r.send(());
                }
            }
            Ok(Cmd::Config { reply }) => {
                let _ = reply.send(t.reconfigure());
            }
            Ok(Cmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                t.off("shutdown");
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        t.supervise();
        if let Err(e) = t.step() {
            *t.sh.error.lock().unwrap() = Some(e.clone());
            t.hub.event("error", &format!("tx{}", t.sh.slot), &format!("transmitter error: {e}"));
            t.off("error");
        }
        if Instant::now() >= t.next_status {
            t.next_status = Instant::now() + if t.sh.state() == TxState::Off { Duration::from_secs(1) } else { STATUS_PERIOD };
            t.status_tick();
        }
    }
}

impl Thread {
    fn src(&self) -> String {
        format!("tx{}", self.sh.slot)
    }

    fn poll_interval(&self) -> Duration {
        let f = self.run.as_ref().and_then(|r| r.pipe.as_ref()).map(|p| p.plan.frame_s).unwrap_or(0.1);
        Duration::from_secs_f64((f / 4.0).clamp(0.002, 0.01))
    }

    fn set_state(&mut self, s: TxState, reason: &str) {
        let ctl = self.sh.controller();
        self.set_state_to(s, reason, ctl);
    }

    /// The new state; `ctl`: the controlling uplink connection to tell.
    fn set_state_to(&mut self, s: TxState, reason: &str, ctl: Option<u64>) {
        let old = std::mem::replace(&mut *self.sh.state.lock().unwrap(), s);
        self.sh.ctrl.lock().unwrap().reason = reason.to_string();
        if old == s && reason != "config" {
            return;
        }
        let v = json!({"type": "tx.state", "slot": self.sh.slot, "state": s.as_str(), "previous": old.as_str(),
                       "reason": reason, "controller": self.sh.controller(), "time": round(unix_time(), 3)});
        let m = Message::Text(v.to_string().into());
        self.hub.broadcast(m.clone());
        if let Some(c) = ctl.and_then(|c| self.hub.get(c)) {
            c.send_control(m);
        }
        let level = if reason == "error" || reason == "heartbeat" || reason == "timeout" || reason == "disconnected" { "warn" } else { "info" };
        self.hub.event(level, &self.src(), &format!("{} -> {} ({reason})", old.as_str(), s.as_str()));
        self.next_status = Instant::now();
    }

    fn rf(&self, c: &TxConfig, atten: f64) -> TxRf {
        TxRf { fs: self.sh.fs, lo_hz: c.tx_lo_hz(), atten_db: atten, dac_pl: true }
    }

    fn idle_atten(&self) -> f64 {
        self.sh.cfg.lock().unwrap().idle_atten_db
    }

    fn arm(&mut self, client: u64, force: bool) -> Result<Value, TxError> {
        let cfgall = self.sh.cfg.lock().unwrap().clone();
        let c = cfgall.tx.clone();
        c.validate(self.sh.fs, cfgall.band()).map_err(|e| TxError::new(400, "invalid", e))?;
        let cur = self.sh.controller();
        if self.sh.state() != TxState::Off && cur != Some(client) {
            if !force {
                return Err(TxError::new(409, "busy", format!("tx{} is controlled by client {}", self.sh.slot, cur.unwrap_or(0))));
            }
            self.off("taken over");
        }
        if self.run.is_none() {
            let hw = (self.factory)().map_err(|e| TxError::new(409, "busy", e))?;
            self.run = Some(Run { hw, pipe: None, preview: None, carrier_only: false });
        } else if let Some(r) = self.run.as_mut() {
            // re-arm while on air: back to armed
            r.hw.stop();
            r.pipe = None;
            self.sh.uplink.lock().unwrap().set_timeline(None);
        }
        let _ = self.radio.tx_atten(cfgall.idle_atten_db);
        if let Err(e) = self.radio.tx_apply(&self.rf(&c, cfgall.idle_atten_db)) {
            self.run = None;
            return Err(TxError::new(503, "radio", e));
        }
        let nonce = crate::util::random_hex(8);
        {
            let mut ctl = self.sh.ctrl.lock().unwrap();
            ctl.controller = Some(client);
            ctl.nonce = Some(nonce.clone());
            ctl.armed_at = Some(Instant::now());
            ctl.on_air_since = None;
        }
        self.sh.heartbeat_us.store(crate::proto::mono_us(), Ordering::SeqCst);
        *self.sh.error.lock().unwrap() = None;
        self.set_state(TxState::Armed, "armed");
        let plan = Plan::new(&c, self.sh.fs).map_err(|e| TxError::new(400, "invalid", e))?;
        Ok(json!({
            "slot": self.sh.slot, "nonce": nonce, "expires_in": cfgall.arm_timeout_s,
            "summary": {
                "freq_hz": c.freq_hz, "tx_lo_hz": c.tx_lo_hz(), "offset_hz": c.offset_hz,
                "sym_rate": round(plan.sym_rate, 3), "modcod": c.modcod().name(), "pilots": c.pilots, "short": c.modcod().short(),
                "rolloff": c.rolloff, "atten_db": c.atten_db, "carrier_only": c.carrier_only,
                "callsign": c.callsign, "timeout_s": c.timeout_s, "heartbeat_s": c.heartbeat_s,
                "occupied_hz": crate::config::occupied_bw(plan.sym_rate, c.rolloff),
                "band_min_hz": cfgall.band_min_hz, "band_max_hz": cfgall.band_max_hz,
                "arm_timeout_s": cfgall.arm_timeout_s,
                "power": super::power::power_json(&c, self.sh.fs, c.atten_db, c.carrier_only),
            },
        }))
    }

    fn check_controller(&self, client: u64) -> Result<(), TxError> {
        match self.sh.controller() {
            Some(c) if c == client => Ok(()),
            Some(c) => Err(TxError::new(409, "busy", format!("tx{} is controlled by client {c}", self.sh.slot))),
            None => Err(TxError::new(409, "not_armed", "arm first (tx.arm)")),
        }
    }

    /// Start the core with the current configuration (on air).
    fn start_core(&mut self) -> Result<(), String> {
        let c = self.sh.config();
        let (params, setup) = tx_params(&c, self.sh.fs)?;
        let r = self.run.as_mut().ok_or("not armed")?;
        r.hw.stop();
        r.hw.start(&setup, params.fs, c.carrier_only)?;
        r.carrier_only = c.carrier_only;
        let base = r.hw.status();
        let now = crate::proto::mono_us();
        if c.carrier_only {
            r.pipe = None;
            self.sh.uplink.lock().unwrap().set_timeline(None);
        } else {
            let mut u = self.sh.uplink.lock().unwrap();
            let p = Pipeline::new(&c, self.sh.fs, &u, now, base)?;
            u.limit_bytes = (p.plan.capacity_bytes() * p.plan.queue_max_ms / 1e3).max(4096.0) as usize;
            u.audio_pes_us = (p.plan.audio_pes_ms * 1e3) as i64;
            u.set_timeline(Some(p.timeline()));
            *self.sh.plan.lock().unwrap() = p.plan.json();
            r.pipe = Some(p);
            if r.preview.is_none() {
                r.preview = Some(TsPath::new(self.sh.slot, self.hub.clone(), None, self.sh.media.clone()).with_epoch(self.sh.epoch.clone()).for_tx());
            }
            if let Some(pv) = r.preview.as_mut() {
                pv.discontinuity();
            }
        }
        self.radio.tx_atten(c.atten_db)?;
        self.snap = Snap::default();
        Ok(())
    }

    fn go_on_air(&mut self, client: u64, confirm: &str) -> Result<(), TxError> {
        self.check_controller(client)?;
        let nonce = self.sh.ctrl.lock().unwrap().nonce.clone();
        if nonce.as_deref() != Some(confirm) {
            return Err(TxError::new(403, "not_confirmed", "the confirmation does not match the arm (tx.armed nonce)"));
        }
        if self.sh.state() == TxState::OnAir {
            return Ok(());
        }
        let cfgall = self.sh.cfg.lock().unwrap().clone();
        cfgall.tx.validate(self.sh.fs, cfgall.band()).map_err(|e| TxError::new(400, "invalid", e))?;
        if let Err(e) = self.start_core() {
            self.stop_core();
            return Err(TxError::new(503, "hardware", e));
        }
        self.sh.ctrl.lock().unwrap().on_air_since = Some(Instant::now());
        self.sh.heartbeat_us.store(crate::proto::mono_us(), Ordering::SeqCst);
        let c = self.sh.config();
        self.set_state(TxState::OnAir, if c.carrier_only { "on air: carrier only" } else { "on air" });
        self.send_rate();
        Ok(())
    }

    /// Core idle, idle attenuation, no timeline.
    fn stop_core(&mut self) {
        if let Some(r) = self.run.as_mut() {
            r.hw.stop();
            r.pipe = None;
        }
        self.sh.uplink.lock().unwrap().set_timeline(None);
        let _ = self.radio.tx_atten(self.idle_atten());
    }

    fn release(&mut self, client: u64) -> Result<(), TxError> {
        self.check_controller(client)?;
        if self.sh.state() == TxState::OnAir {
            self.stop_core();
            self.sh.ctrl.lock().unwrap().armed_at = Some(Instant::now());
            self.set_state(TxState::Armed, "released");
        }
        Ok(())
    }

    fn off(&mut self, reason: &str) {
        if self.run.is_some() || self.sh.state() != TxState::Off {
            self.stop_core();
            self.run = None; // closes the core (and its lock)
            let was = self.sh.controller();
            {
                let mut c = self.sh.ctrl.lock().unwrap();
                c.controller = None;
                c.nonce = None;
                c.armed_at = None;
                c.on_air_since = None;
            }
            self.set_state_to(TxState::Off, reason, was);
        }
    }

    fn reconfigure(&mut self) -> Result<(), TxError> {
        let c = self.sh.config();
        match self.sh.state() {
            TxState::Off => Ok(()),
            TxState::Armed => {
                let _ = self.radio.tx_apply(&self.rf(&c, self.idle_atten()));
                self.send_rate();
                Ok(())
            }
            TxState::OnAir => {
                let live = self.run.as_ref().and_then(|r| r.pipe.as_ref()).is_some_and(|p| {
                    let (params, _) = match tx_params(&c, self.sh.fs) {
                        Ok(x) => x,
                        Err(_) => return false,
                    };
                    let old = &p.params;
                    params.sym_rate == old.sym_rate
                        && params.modcod == old.modcod
                        && params.pilots == old.pilots
                        && params.rolloff == old.rolloff
                        && params.gold == old.gold
                        && Plan::build(&c, self.sh.fs, KeyBudget::for_config(&c, Some(p.codecs.0), p.plan.key_budget.measurement())).is_ok_and(|n| n == p.plan)
                        && c.callsign == self.cfg_callsign(p)
                }) && self.run.as_ref().is_some_and(|r| r.carrier_only == c.carrier_only);
                let rf = self.rf(&c, c.atten_db);
                self.radio.tx_apply(&rf).map_err(|e| TxError::new(503, "radio", e))?;
                if live {
                    let (_, setup) = tx_params(&c, self.sh.fs).map_err(|e| TxError::new(400, "invalid", e))?;
                    if let Some(r) = self.run.as_mut() {
                        r.hw.set_nco(setup.nco_finc, setup.ctrl);
                        if let Some(p) = r.pipe.as_mut() {
                            p.params.offset_hz = c.offset_hz;
                        }
                    }
                } else {
                    self.start_core().map_err(|e| TxError::new(503, "hardware", e))?;
                    self.set_state(TxState::OnAir, "config");
                }
                self.send_rate();
                Ok(())
            }
        }
    }

    fn cfg_callsign(&self, p: &Pipeline) -> String {
        p.mux.config().service.as_ref().map(|s| s.1.clone()).unwrap_or_default()
    }

    /// The target bit rates to the controller (`tx.rate`).
    fn send_rate(&self) {
        let Some(c) = self.sh.controller().and_then(|c| self.hub.get(c)) else { return };
        let mut v = self.sh.plan.lock().unwrap().clone();
        v["type"] = "tx.rate".into();
        v["slot"] = json!(self.sh.slot);
        c.send_control(Message::Text(v.to_string().into()));
    }

    /// Heartbeat, hard timeout, arm timeout.
    fn supervise(&mut self) {
        let st = self.sh.state();
        if st == TxState::Off {
            return;
        }
        let (hb_s, timeout_s, arm_s) = {
            let c = self.sh.cfg.lock().unwrap();
            (c.tx.heartbeat_s, c.tx.timeout_s, c.arm_timeout_s)
        };
        let age = (crate::proto::mono_us() - self.sh.heartbeat_us.load(Ordering::SeqCst)) as f64 / 1e6;
        if age > hb_s {
            self.off("heartbeat");
            return;
        }
        let ctl = self.sh.ctrl.lock().unwrap().clone();
        if st == TxState::OnAir && ctl.on_air_since.is_some_and(|t| t.elapsed().as_secs_f64() > timeout_s) {
            self.off("timeout");
            return;
        }
        if st == TxState::Armed && ctl.armed_at.is_some_and(|t| t.elapsed().as_secs_f64() > arm_s) {
            self.off("arm_timeout");
        }
    }

    fn step(&mut self) -> Result<(), String> {
        let Some(r) = self.run.as_mut() else { return Ok(()) };
        let Some(p) = r.pipe.as_mut() else { return Ok(()) };
        // a new codec declaration: a new muxer (a new TS)
        let dv = self.sh.uplink.lock().unwrap().decl_version;
        if dv != p.decl_version {
            self.start_core()?;
            self.set_state(TxState::OnAir, "config");
            self.send_rate();
            return Ok(());
        }
        let r = self.run.as_mut().unwrap();
        let p = r.pipe.as_mut().unwrap();
        let pv = r.preview.as_mut().filter(|t| t.watched());
        let regs = p.step(r.hw.as_mut(), &self.sh.uplink, crate::proto::mono_us(), pv)?;
        self.last_regs = regs;
        // the client is told to send a key frame (after a drop, at the start)
        let want_key = self.sh.uplink.lock().unwrap().take_key_request();
        if want_key {
            if let Some(c) = self.sh.controller().and_then(|c| self.hub.get(c)) {
                c.send_control(Message::Text(json!({"type": "tx.keyframe", "slot": self.sh.slot}).to_string().into()));
            }
        }
        Ok(())
    }

    /// The 1 s rates from the counters.
    fn update_rates(&mut self, data: u32) {
        let now = Instant::now();
        let u = self.sh.uplink.lock().unwrap().stats;
        let (ts, nulls) = self.run.as_ref().and_then(|r| r.pipe.as_ref()).map(|p| (p.stats.ts_packets, p.stats.null_packets)).unwrap_or((0, 0));
        let cur = Snap { t: Some(now), ts, nulls, vbytes: u.video_bytes, abytes: u.audio_bytes, inbytes: u.bytes_in, data };
        match self.snap.t {
            Some(t) if (now - t).as_secs_f64() >= 1.0 => {
                let el = (now - t).as_secs_f64();
                let s = self.snap;
                let d = |a: u64, b: u64| a.saturating_sub(b) as f64 * 8.0 / el;
                self.rates = Rates {
                    ts_bps: d(cur.ts, s.ts) * TS_LEN as f64,
                    useful_bps: d(cur.ts.saturating_sub(cur.nulls), s.ts.saturating_sub(s.nulls)) * TS_LEN as f64,
                    video_bps: d(cur.vbytes, s.vbytes),
                    audio_bps: d(cur.abytes, s.abytes),
                    in_bps: d(cur.inbytes, s.inbytes),
                    frame_rate: cur.data.wrapping_sub(s.data) as f64 / el,
                };
                self.snap = cur;
            }
            Some(_) => {}
            None => self.snap = cur,
        }
    }

    fn status_tick(&mut self) {
        let st = self.sh.state();
        let el = self.cpu.1.elapsed().as_secs_f64();
        if el >= 1.0 {
            let c = thread_cpu_ns();
            self.cpu = (c, Instant::now(), (c - self.cpu.0) as f64 / 1e9 / el * 100.0);
        }
        let v = if st == TxState::Off {
            let mut v = off_status(&self.sh);
            v["cpu_pct"] = json!(round(self.cpu.2, 2));
            v["loopback"] = crate::radio::loopback_json(self.radio.loopback());
            v
        } else {
            let regs = self.run.as_ref().map(|r| r.hw.status()).unwrap_or_default();
            self.last_regs = regs;
            let pipe_stats = self.run.as_ref().and_then(|r| r.pipe.as_ref()).map(|p| p.stats);
            self.update_rates(regs.data_frames);
            self.on_air_status(st, &regs, pipe_stats)
        };
        // the slot's plan: the running pipeline's, else the next
        // transmission's (it follows the uplink's key-frame measurement)
        if self.run.as_ref().and_then(|r| r.pipe.as_ref()).is_none() {
            let c = self.sh.config();
            if let Ok(p) = self.sh.next_plan(&c) {
                *self.sh.plan.lock().unwrap() = p.json();
            }
        }
        let s = v.to_string();
        *self.sh.status.lock().unwrap() = v;
        let m = Message::Text(s.into());
        self.hub.publish_latest(Stream::TxStatus(self.sh.slot), m.clone());
        if let Some(c) = self.sh.controller().and_then(|c| self.hub.get(c)) {
            c.send_latest_key(TX_STATUS_KEY, m);
        }
    }

    fn on_air_status(&self, st: TxState, regs: &TxRegs, ps: Option<PipeStats>) -> Value {
        let c = self.sh.config();
        let ctl = self.sh.ctrl.lock().unwrap().clone();
        let r = self.run.as_ref();
        let p = r.and_then(|r| r.pipe.as_ref());
        // the plan in force (on air), else the next transmission's
        let plan = p.map(|p| p.plan.clone()).or_else(|| self.sh.next_plan(&c).ok());
        let in_flight = p.map(|p| p.in_flight(regs)).unwrap_or(0);
        let u = self.sh.uplink.lock().unwrap();
        let us = u.stats;
        let backlog = u.backlog();
        let qlen = u.queue_len();
        drop(u);
        let cap = plan.as_ref().map(|p| p.capacity_bps).unwrap_or(f64::NAN);
        let ps = ps.unwrap_or_default();
        let mean = |s: i64, n: u64| if n > 0 { num(round(s as f64 / n as f64 / 1e3, 2)) } else { Value::Null };
        let frame_ms = plan.as_ref().map(|p| p.frame_s * 1e3).unwrap_or(f64::NAN);
        let queue_ms = backlog as f64 * 8.0 / cap * 1e3;
        let on_air_s = ctl.on_air_since.map(|t| t.elapsed().as_secs_f64());
        let hb_age = (crate::proto::mono_us() - self.sh.heartbeat_us.load(Ordering::SeqCst)) as f64 / 1e6;
        let air_wait = if ps.air_waits > 0 { ps.air_wait_us_sum as f64 / ps.air_waits as f64 / 1e3 } else { f64::NAN };
        let qwait = if ps.queue_waits > 0 { ps.queue_wait_us_sum as f64 / ps.queue_waits as f64 / 1e3 } else { f64::NAN };
        // arrival -> into the muxer, -> its BBFRAME on air (half a frame on average)
        let daemon_to_air = qwait + air_wait + frame_ms / 2.0;
        let (sps, rrc, cic) = tx_params(&c, self.sh.fs).map(|(_, s)| (s.sps, s.rrc_p, s.cic_r)).unwrap_or((0, 0, 0));
        let arm_left = match (st, ctl.armed_at) {
            (TxState::Armed, Some(t)) => Some(round((self.sh.cfg.lock().unwrap().arm_timeout_s - t.elapsed().as_secs_f64()).max(0.0), 1)),
            _ => None,
        };
        let radio = self.radio.tx_state();
        let atten = if st == TxState::OnAir { c.atten_db } else { self.idle_atten() };
        let carrier = r.is_some_and(|r| r.carrier_only) && st == TxState::OnAir;
        json!({
            "type": "tx.status", "slot": self.sh.slot, "time": round(unix_time(), 3), "available": true,
            "state": st.as_str(), "controller": ctl.controller, "reason": ctl.reason,
            "carrier_only": r.is_some_and(|r| r.carrier_only) && st == TxState::OnAir,
            "freq_hz": c.freq_hz, "tx_lo_hz": c.tx_lo_hz(), "offset_hz": c.offset_hz,
            "sym_rate": plan.as_ref().map(|p| round(p.sym_rate, 3)), "sym_rate_config": c.sym_rate,
            "sps": {"total": sps, "rrc": rrc, "cic": cic, "text": format!("{rrc} x {cic}")},
            "modcod": c.modcod().name(), "pilots": c.pilots, "short": c.modcod().short(), "rolloff": c.rolloff, "gold": c.gold,
            "atten_db": atten,
            "power": super::power::power_json(&c, self.sh.fs, atten, carrier),
            "loopback": radio.get("loopback").cloned().unwrap_or(Value::Null),
            "radio": radio,
            "on_air_s": on_air_s.map(|s| round(s, 1)),
            "timeout_left_s": on_air_s.map(|s| round((c.timeout_s - s).max(0.0), 1)),
            "arm_expires_in_s": arm_left,
            "heartbeat_age_s": round(hb_age, 2),
            "frames": {
                "data": regs.data_frames, "dummy": regs.dummy_frames, "len_errors": regs.len_errors,
                "hdr_errors": regs.hdr_errors, "underruns": regs.dac_underrun, "fifo_level": regs.fifo_level,
                "fifo_frames": regs.fifo_frames, "in_flight": in_flight, "built": ps.frames_built,
                "rate": round(self.rates.frame_rate, 2), "frame_ms": num(round(frame_ms, 3)),
            },
            "rates": {
                "ts_capacity_bps": num(cap.round()), "ts_out_bps": self.rates.ts_bps.round(),
                "ts_useful_bps": self.rates.useful_bps.round(),
                "null_pct": if self.rates.ts_bps > 0.0 { num(round(100.0 * (1.0 - self.rates.useful_bps / self.rates.ts_bps), 2)) } else { Value::Null },
                "in_bps": self.rates.in_bps.round(), "video_bps": self.rates.video_bps.round(), "audio_bps": self.rates.audio_bps.round(),
                "target_video_bps": plan.as_ref().map(|p| p.video_bps.floor()), "target_audio_bps": plan.as_ref().map(|p| p.audio_bps),
            },
            "mux": {
                "queue_bytes": backlog, "queue_items": qlen, "queue_ms": num(round(queue_ms, 1)),
                "queue_max_ms": plan.as_ref().map(|p| round(p.queue_max_ms, 1)), "delay_ms": plan.as_ref().map(|p| round(p.delay_ms, 1)),
                "psi_interval_ms": plan.as_ref().map(|p| round(p.psi_interval_ms, 1)),
                "sdt_interval_ms": plan.as_ref().map(|p| round(p.sdt_interval_ms, 1)),
                "pcr_interval_ms": plan.as_ref().map(|p| round(p.pcr_interval_ms, 1)),
                "audio_pes_ms": plan.as_ref().map(|p| round(p.audio_pes_ms, 1)),
                "ts_packets": ps.ts_packets, "null_packets": ps.null_packets, "skipped_packets": ps.skipped_packets,
                "video_aus": ps.video_aus, "audio_pes": ps.audio_pes, "late_aus": ps.late_aus, "late_video": ps.late_video,
                "codecs": p.map(|p| json!({"video": crate::media::codec_name(p.codecs.0), "audio": crate::media::codec_name(p.codecs.1)})),
            },
            "keyframe": keyframe_status(&self.sh, p.map(|p| &p.plan)),
            "uplink": us,
            "latency": {
                "queue_wait_ms": mean(ps.queue_wait_us_sum, ps.queue_waits),
                "queue_wait_max_ms": round(ps.queue_wait_us_max as f64 / 1e3, 2),
                "air_wait_ms": mean(ps.air_wait_us_sum, ps.air_waits),
                "daemon_to_air_ms": num(round(daemon_to_air, 1)),
            },
            "cpu_pct": round(self.cpu.2, 2),
            "error": self.sh.error.lock().unwrap().clone(),
        })
    }
}

