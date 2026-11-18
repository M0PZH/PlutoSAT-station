//! A DATV receive slot: one std thread that holds its slot of the RX core
//! while the slot runs (the shared receiver device, `driver.rs`, is opened
//! with the first slot started and closed with the last one stopped, so the
//! CLI can use it again), polls
//! the DMA packets at a rate that follows the frame duration, decodes the
//! status at 5 Hz, reads constellation snapshots, runs the MODCOD scan and
//! feeds the TS path. With the PLS decoder (core >= 1.2) it reads PLS_DATA
//! on every poll for the scan's detections and the false-lock watchdog
//! (fixed MODCOD: `watchdog.rs`; the scan restarts in place itself).

use super::driver::{mer_db, RxHw, PKT_BYTES};
use super::scan::{Hyp, Mode, Obs, Phase, Scanner};
use super::tspath::{TsPath, UdpOut};
use super::watchdog::{Watchdog, WdObs};
use crate::config::{ModcodSel, RxConfig, UdpCfg};
use crate::hub::{Hub, Stream};
use crate::proto;
use crate::util::{num, round, unix_time, unix_us};
use axum::body::Bytes;
use axum::extract::ws::Message;
use plutosat_dsp::dvbs2::rx::{
    BerMeter, FrameTracker, PacketHeader, PacketResult, PlsAction, PlsDecode, PlsDetector, PlsStatus, RxSetup, RxStatus, StatusRegs, VERSION_8PSK,
    PLS_NAMES,
};
use plutosat_dsp::modcod::Modcod;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Opens the receiver core (board: UIO; tests / sim: the fake core).
pub type HwFactory = Arc<dyn Fn() -> Result<Box<dyn RxHw>, String> + Send + Sync>;

pub const STATUS_PERIOD: Duration = Duration::from_millis(200);
/// The scan's clock while scanning or lost (dwells end on time).
const SCAN_PERIOD: Duration = Duration::from_millis(20);
const IDLE_PERIOD: Duration = Duration::from_secs(1);

/// What the API reads of a slot.
pub struct SlotShared {
    pub slot: u8,
    pub available: bool,
    pub cfg: Mutex<RxConfig>,
    pub udp: Mutex<UdpCfg>,
    pub running: AtomicBool,
    pub status: Mutex<Value>,
    /// The latest `rx.media` message (JSON text, empty before the first).
    pub media: Arc<Mutex<String>>,
    /// Media counters of the TS path (`GET /api/stats` `slots`).
    pub media_stats: Mutex<Value>,
    /// Timeline epoch of the slot's media (api.md 3.4).
    pub epoch: Arc<std::sync::atomic::AtomicU32>,
    pub adc_rate: f64,
    /// The beacon lock: the slot's DDC follows its correction (set once by
    /// the app; none: no correction).
    pub beacon: std::sync::OnceLock<Arc<crate::beacon::Shared>>,
}

enum Cmd {
    Start(tokio::sync::oneshot::Sender<Result<(), String>>),
    Stop(tokio::sync::oneshot::Sender<Result<(), String>>),
    Udp,
    Shutdown,
}

pub struct Slot {
    pub shared: Arc<SlotShared>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn idle_status(slot: u8, available: bool, error: Option<&str>) -> Value {
    json!({
        "type": "rx.status", "slot": slot, "time": round(unix_time(), 3), "running": false,
        "available": available, "state": if error.is_some() { "error" } else { "idle" },
        "fs_state": null, "locked": false, "error": error,
    })
}

impl Slot {
    /// A slot; with `factory == None` it is not available (no core).
    pub fn new(slot: u8, cfg: RxConfig, udp: UdpCfg, adc_rate: f64, hub: Arc<Hub>, factory: Option<HwFactory>) -> Slot {
        let available = factory.is_some();
        let shared = Arc::new(SlotShared {
            slot,
            available,
            cfg: Mutex::new(cfg),
            udp: Mutex::new(udp),
            running: AtomicBool::new(false),
            status: Mutex::new(idle_status(slot, available, None)),
            media: Arc::new(Mutex::new(String::new())),
            media_stats: Mutex::new(json!({"slot": slot})),
            epoch: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            adc_rate,
            beacon: std::sync::OnceLock::new(),
        });
        let (tx, thread) = match factory {
            Some(f) => {
                let (tx, rx) = mpsc::channel();
                let sh = shared.clone();
                let t = std::thread::Builder::new()
                    .name(format!("rx{slot}"))
                    .spawn(move || thread_main(sh, hub, f, rx))
                    .expect("spawn rx thread");
                (Some(tx), Some(t))
            }
            None => (None, None),
        };
        Slot { shared, tx: Mutex::new(tx), thread: Mutex::new(thread) }
    }

    fn send(&self, c: Cmd) -> Result<(), String> {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.send(c).map_err(|_| "receiver thread gone".to_string()),
            None => Err(format!("rx{} is not available in this bitstream", self.shared.slot)),
        }
    }

    pub async fn start(&self) -> Result<(), String> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Start(t))?;
        r.await.map_err(|_| "receiver thread gone".to_string())?
    }

    pub async fn stop(&self) -> Result<(), String> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Stop(t))?;
        r.await.map_err(|_| "receiver thread gone".to_string())?
    }

    /// Apply a new configuration (restarts a running slot).
    pub async fn configure(&self, cfg: RxConfig) -> Result<(), String> {
        cfg.validate(self.shared.adc_rate)?;
        *self.shared.cfg.lock().unwrap() = cfg;
        if self.shared.running.load(Ordering::SeqCst) {
            self.start().await?;
        }
        Ok(())
    }

    pub fn set_udp(&self, u: UdpCfg) -> Result<(), String> {
        u.validate()?;
        *self.shared.udp.lock().unwrap() = u;
        if self.shared.available {
            self.send(Cmd::Udp)?;
        }
        Ok(())
    }

    /// Stop the thread (the core is left idle).
    pub fn shutdown(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn thread_main(sh: Arc<SlotShared>, hub: Arc<Hub>, factory: HwFactory, rx: mpsc::Receiver<Cmd>) {
    let mut run: Option<Run> = None;
    let mut next_idle = Instant::now();
    loop {
        let timeout = match &run {
            Some(r) => r.poll_interval(),
            None => next_idle.saturating_duration_since(Instant::now()),
        };
        match rx.recv_timeout(timeout) {
            Ok(Cmd::Start(reply)) => {
                // (re)start with the current configuration
                if let Some(mut r) = run.take() {
                    r.finish();
                }
                let cfg = sh.cfg.lock().unwrap().clone();
                let udp = sh.udp.lock().unwrap().clone();
                let res = factory().and_then(|hw| Run::new(sh.clone(), hub.clone(), hw, cfg, &udp));
                match res {
                    Ok(r) => {
                        sh.running.store(true, Ordering::SeqCst);
                        hub.event("info", &format!("rx{}", sh.slot), &format!("started: {}", r.describe()));
                        run = Some(r);
                        let _ = reply.send(Ok(()));
                    }
                    Err(e) => {
                        sh.running.store(false, Ordering::SeqCst);
                        *sh.status.lock().unwrap() = idle_status(sh.slot, true, Some(&e));
                        hub.event("error", &format!("rx{}", sh.slot), &format!("start failed: {e}"));
                        let _ = reply.send(Err(e));
                    }
                }
                publish_config(&sh, &hub);
            }
            Ok(Cmd::Stop(reply)) => {
                if let Some(mut r) = run.take() {
                    r.finish();
                    hub.event("info", &format!("rx{}", sh.slot), "stopped");
                }
                sh.running.store(false, Ordering::SeqCst);
                *sh.status.lock().unwrap() = idle_status(sh.slot, true, None);
                publish_config(&sh, &hub);
                let _ = reply.send(Ok(()));
            }
            Ok(Cmd::Udp) => {
                if let Some(r) = run.as_mut() {
                    r.set_udp(&sh.udp.lock().unwrap().clone());
                }
            }
            Ok(Cmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(mut r) = run.take() {
                    r.finish();
                }
                sh.running.store(false, Ordering::SeqCst);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        match run.as_mut() {
            Some(r) => {
                if let Err(e) = r.step() {
                    let mut r = run.take().unwrap();
                    r.finish();
                    sh.running.store(false, Ordering::SeqCst);
                    *sh.status.lock().unwrap() = idle_status(sh.slot, true, Some(&e));
                    hub.event("error", &format!("rx{}", sh.slot), &format!("receiver error: {e}"));
                    publish_config(&sh, &hub);
                }
            }
            None => {
                if Instant::now() >= next_idle {
                    next_idle = Instant::now() + IDLE_PERIOD;
                    let mut st = sh.status.lock().unwrap();
                    st["time"] = json!(round(unix_time(), 3));
                    hub.publish_latest(Stream::Status(sh.slot), Message::Text(st.to_string().into()));
                }
            }
        }
    }
}

pub fn publish_config(sh: &SlotShared, hub: &Hub) {
    let v = json!({
        "type": "rx.config", "slot": sh.slot, "running": sh.running.load(Ordering::SeqCst),
        "config": *sh.cfg.lock().unwrap(),
    });
    hub.broadcast(Message::Text(v.to_string().into()));
}

/// Hardware counters accumulated over core restarts (each soft reset
/// clears them).
#[derive(Default, Clone, Copy)]
struct Acc {
    frames: u64,
    ldpc_frames: u64,
    ldpc_failed: u64,
    bch_corrected: u64,
    bch_failed: u64,
    pkt_dropped: u64,
    fs_found: u64,
    fs_flywheel: u64,
    fs_lost: u64,
    carrier_acq: u64,
    false_lock: u64,
    retype: u64,
    overflows: u64,
    llrq_dropped: u64,
}

impl Acc {
    fn of(s: &RxStatus, r: &StatusRegs) -> Acc {
        Acc {
            frames: r.frames as u64,
            ldpc_frames: s.ldpc_frames as u64,
            ldpc_failed: s.ldpc_failed as u64,
            bch_corrected: s.bch_corrected as u64,
            bch_failed: s.bch_failed as u64,
            pkt_dropped: s.pkt_dropped as u64,
            fs_found: s.fs_found as u64,
            fs_flywheel: s.fs_flywheel as u64,
            fs_lost: s.fs_lost as u64,
            carrier_acq: s.carrier_acq as u64,
            false_lock: s.false_lock as u64,
            retype: s.carrier_retype as u64,
            overflows: s.overflows as u64,
            llrq_dropped: s.llrq.map(|q| q.dropped as u64).unwrap_or(0),
        }
    }

    fn add(&self, o: &Acc) -> Acc {
        Acc {
            frames: self.frames + o.frames,
            ldpc_frames: self.ldpc_frames + o.ldpc_frames,
            ldpc_failed: self.ldpc_failed + o.ldpc_failed,
            bch_corrected: self.bch_corrected + o.bch_corrected,
            bch_failed: self.bch_failed + o.bch_failed,
            pkt_dropped: self.pkt_dropped + o.pkt_dropped,
            fs_found: self.fs_found + o.fs_found,
            fs_flywheel: self.fs_flywheel + o.fs_flywheel,
            fs_lost: self.fs_lost + o.fs_lost,
            carrier_acq: self.carrier_acq + o.carrier_acq,
            false_lock: self.false_lock + o.false_lock,
            retype: self.retype + o.retype,
            overflows: self.overflows + o.overflows,
            llrq_dropped: self.llrq_dropped + o.llrq_dropped,
        }
    }
}

/// A running slot.
struct Run {
    sh: Arc<SlotShared>,
    hub: Arc<Hub>,
    hw: Box<dyn RxHw>,
    cfg: RxConfig,
    /// The beacon lock's correction in the DDC, Hz, and the DDC_FINC
    /// written for offset + correction.
    corr: f64,
    corr_finc: u32,
    /// DDC decimation R x D and the exact symbol rate.
    decim: (u32, u32),
    sr: f64,
    hyp: Hyp,
    scanner: Option<Scanner>,
    tracker: FrameTracker,
    ts: TsPath,
    pkt: Vec<u8>,
    t0: Instant,
    // accumulated over restarts
    acc: Acc,
    cur: Acc,
    trk_bad: u64,
    trk_lost: u64,
    trk_crc: u64,
    // per status period
    ok_frames: u32,
    failed_frames: u32,
    last_ok: Option<Instant>,
    was_locked: bool,
    next_status: Instant,
    ber: BerMeter,
    ber_t: Instant,
    ber_val: (f64, f64),
    // rates (1 s window)
    rate_t: Instant,
    rate_ts: u64,
    rate_frames: u64,
    frames_total: u64,
    ts_pps: f64,
    frame_rate: f64,
    // constellation
    snap: Vec<(i16, i16)>,
    next_snap: Instant,
    const_seq: u32,
    mer: Option<f64>,
    locked_at: Option<Instant>,
    scan_started: Instant,
    /// PLS detections for the scan (core >= 1.2, scan.pls): the rule of
    /// dvbs2-rx --detect for the loaded hypothesis.
    pls_det: Option<PlsDetector>,
    pls_found: Option<PlsDecode>,
    /// A decode of the loaded hypothesis since the last scan update.
    pls_confirm: bool,
    next_scan: Instant,
    pls_unsupported: Option<String>,
    /// What happened under the loaded hypothesis (the debug log of the scan).
    hyp_dbg: HypDbg,
    /// A confident PLS decode of a code the core receives with the loaded
    /// pilots (any code rate) since the last scan update.
    pls_decode: bool,
    /// Short-frame MODCODs (bit m) confidently decoded since the load (the
    /// core's PLS_SEEN has normal frames only).
    pls_seen_short: u32,
    /// The core receives 8PSK and short frames (RX core 2.1).
    psk8: bool,
    /// The latest confident data header decode (any code, any pilots) since
    /// the last scan update, with its equal decodes in a row (the scan's
    /// status shows it).
    pls_last: Option<(PlsDecode, u32)>,
    pls_run: (u32, u32),
    /// The false-lock watchdog (fixed MODCOD) and what it saw since its
    /// last update: decoded / failed frames, a decode of the loaded code.
    wd: Option<Watchdog>,
    wd_ok: u32,
    wd_failed: u32,
    wd_header: bool,
    /// PLS_DATA's last decode count.
    pls_prev: Option<u16>,
}

/// The debug log's record of one loaded hypothesis.
#[derive(Default)]
struct HypDbg {
    t: Option<Instant>,
    ok: u32,
    failed: u32,
    fs_at: Option<f64>,
    ok_at: Option<f64>,
    /// The watchdog's first header evidence (fixed MODCOD).
    hdr_at: Option<f64>,
    pls_n: Option<u16>,
    decodes: Vec<String>,
}

impl HypDbg {
    fn el(&self) -> f64 {
        self.t.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0)
    }
}

impl Run {
    fn new(sh: Arc<SlotShared>, hub: Arc<Hub>, hw: Box<dyn RxHw>, cfg: RxConfig, udp: &UdpCfg) -> Result<Run, String> {
        let (cr, fd, sr) = cfg.decimation(sh.adc_rate)?;
        let decim = (cr, fd);
        let now = Instant::now();
        let t = 0.0;
        let psk8 = hw.version() >= VERSION_8PSK;
        let (hyp, scanner) = match cfg.modcod {
            ModcodSel::Fixed(m) => {
                let code = cfg.fixed_code().ok_or_else(|| format!("{}: no short FECFRAME", m.name()))?;
                (Hyp { modcod: code, pilots: cfg.pilots }, None)
            }
            ModcodSel::Auto => {
                let s = Scanner::new(cfg.scan.clone(), sr, t, RxSetup::has_pls(hw.version())).with_8psk(psk8);
                (s.current, Some(s))
            }
        };
        let wd = scanner.is_none().then(|| Watchdog::new(cfg.watchdog.clone(), hyp.frame_s(sr), RxSetup::has_pls(hw.version())));
        let udp_out = if udp.enabled { Some(UdpOut::new(udp)?) } else { None };
        let ts = TsPath::new(sh.slot, hub.clone(), udp_out, sh.media.clone()).with_epoch(sh.epoch.clone());
        // a slot that starts takes the beacon lock's correction at once
        let corr = sh.beacon.get().map(|b| b.datv_target()).unwrap_or(0.0);
        if let Some(b) = sh.beacon.get() {
            b.rx_running[sh.slot as usize % 2].store(true, Ordering::Relaxed);
        }
        let mut r = Run {
            corr,
            corr_finc: 0,
            sh,
            hub,
            hw,
            decim,
            sr,
            hyp,
            scanner,
            tracker: FrameTracker::new(),
            ts,
            pkt: vec![0u8; PKT_BYTES],
            t0: now,
            acc: Acc::default(),
            cur: Acc::default(),
            trk_bad: 0,
            trk_lost: 0,
            trk_crc: 0,
            ok_frames: 0,
            failed_frames: 0,
            last_ok: None,
            was_locked: false,
            next_status: now,
            ber: BerMeter::default(),
            ber_t: now,
            ber_val: (f64::NAN, f64::NAN),
            rate_t: now,
            rate_ts: 0,
            rate_frames: 0,
            frames_total: 0,
            ts_pps: 0.0,
            frame_rate: 0.0,
            snap: Vec::with_capacity(1024),
            next_snap: now,
            const_seq: 0,
            mer: None,
            locked_at: None,
            scan_started: now,
            pls_det: None,
            pls_found: None,
            pls_confirm: false,
            next_scan: now,
            pls_unsupported: None,
            hyp_dbg: HypDbg::default(),
            pls_decode: false,
            pls_seen_short: 0,
            psk8,
            pls_last: None,
            pls_run: (u32::MAX, 0),
            wd,
            wd_ok: 0,
            wd_failed: 0,
            wd_header: false,
            pls_prev: None,
            cfg,
        };
        r.load(hyp)?;
        Ok(r)
    }

    fn describe(&self) -> String {
        format!(
            "{:.1} S/s (decimation {} x {}), offset {:.0} Hz, MODCOD {}",
            self.sr,
            self.decim.0,
            self.decim.1,
            self.cfg.offset_hz,
            match self.cfg.fixed_code() {
                None => "auto".to_string(),
                Some(m) => Hyp { modcod: m, pilots: self.cfg.pilots }.to_string(),
            },
        )
    }

    fn now_s(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Load a MODCOD / pilots hypothesis: register values, core restart.
    fn load(&mut self, h: Hyp) -> Result<(), String> {
        let mut s = self.cfg.rx_params(self.sh.adc_rate, h.modcod, h.pilots).setup().map_err(|e| e.0)?;
        // the DDC takes the beacon lock's correction with the offset
        s.ddc_finc = ddc_finc(self.cfg.offset_hz + self.corr, self.sh.adc_rate);
        self.corr_finc = s.ddc_finc;
        // keep the counters of the previous run of the core
        self.acc = self.acc.add(&self.cur);
        self.cur = Acc::default();
        self.trk_bad += self.tracker.bad;
        self.trk_lost += self.tracker.lost;
        self.trk_crc += self.tracker.deframer.stats.crc_errors;
        let d = std::mem::take(&mut self.hyp_dbg);
        if d.t.is_some() && tracing::enabled!(tracing::Level::DEBUG) {
            tracing::debug!(
                "{}: {} for {:.3} s: {} ok, {} failed frames, frame sync locked at {:?} s, first ok at {:?} s, PLS [{}]; now {}",
                if self.scanner.is_some() { "scan" } else { "fixed" },
                self.hyp,
                d.el(),
                d.ok,
                d.failed,
                d.fs_at.map(|x| (x * 1e3).round() / 1e3),
                d.ok_at.map(|x| (x * 1e3).round() / 1e3),
                d.decodes.join(", "),
                h,
            );
        }
        self.hw.stop();
        self.hw.start(&s)?;
        self.hyp_dbg = HypDbg { t: Some(Instant::now()), pls_n: self.hw.pls_data().map(|v| (v >> 16) as u16), ..Default::default() };
        // detections count decodes of this run of the core only
        self.pls_found = None;
        self.pls_confirm = false;
        self.pls_decode = false;
        self.pls_seen_short = 0;
        self.pls_prev = self.hw.pls_data().map(|v| (v >> 16) as u16);
        if let Some(w) = self.wd.as_mut() {
            w.restarted();
        }
        (self.wd_ok, self.wd_failed, self.wd_header) = (0, 0, false);
        let t = self.now_s();
        self.pls_det = match (&self.scanner, self.hw.pls_data()) {
            (Some(sc), Some(v)) if sc.uses_pls() => {
                Some(PlsDetector::new(sc.pls_count(), self.sr, f64::INFINITY, h.modcod, h.pilots, v, t).with_dwell_s(f64::INFINITY).with_8psk(self.psk8))
            }
            _ => None,
        };
        self.hyp = h;
        self.tracker = FrameTracker::new();
        self.ber = BerMeter::default();
        self.ber_t = Instant::now();
        self.ts.discontinuity();
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        // half a frame, 2..5 ms: the DMA queue (4 transfers) never runs dry
        // and a frame waits at most 5 ms in memory (latency)
        Duration::from_secs_f64((self.hyp.frame_s(self.sr) / 2.0).clamp(0.002, 0.005))
    }

    fn set_udp(&mut self, u: &UdpCfg) {
        self.ts.udp = if u.enabled {
            match UdpOut::new(u) {
                Ok(o) => Some(o),
                Err(e) => {
                    self.hub.event("error", &format!("rx{}", self.sh.slot), &format!("UDP output: {e}"));
                    None
                }
            }
        } else {
            None
        };
    }

    fn locked(&self) -> bool {
        let loss = (4.0 * self.hyp.frame_s(self.sr)).max(1.0);
        self.last_ok.is_some_and(|t| t.elapsed().as_secs_f64() < loss)
    }

    /// Follow the beacon lock's correction: steps of at most
    /// `beacon.max_step_hz` per poll (2..5 ms), one DDC_FINC write each
    /// (the RX core's DDC NCO keeps its phase accumulator on a FINC write).
    fn follow_correction(&mut self) {
        let Some(b) = self.sh.beacon.get() else { return };
        let d = b.datv_target() - self.corr;
        if d == 0.0 {
            return;
        }
        let m = b.max_step_hz();
        self.corr += d.clamp(-m, m);
        let f = ddc_finc(self.cfg.offset_hz + self.corr, self.sh.adc_rate);
        if f != self.corr_finc {
            self.hw.set_ddc_finc(f);
            self.corr_finc = f;
        }
    }

    fn step(&mut self) -> Result<(), String> {
        self.follow_correction();
        // DMA packets (bounded per step)
        for _ in 0..64 {
            let Some(n) = self.hw.poll_packet(&mut self.pkt)? else { break };
            self.ts.rx_us = proto::mono_us();
            // the first frame that decodes after a gap (acquisition, loss of
            // lock) starts a new timeline: flag it before its TS goes out
            if PacketHeader::parse(&self.pkt[..n]).bch_ok && !self.locked() {
                self.ts.discontinuity();
            }
            let ts = &mut self.ts;
            let r = self.tracker.packet(&self.pkt[..n], |p| ts.packet(p));
            ts.flush();
            match r {
                PacketResult::Packets(_) => {
                    if self.hyp_dbg.ok_at.is_none() {
                        self.hyp_dbg.ok_at = Some(self.hyp_dbg.el());
                        tracing::debug!(
                            "{}: {}: first frame ok after {:.3} s, {} failed before, frame sync locked at {:?} s, PLS [{}]{}",
                            if self.scanner.is_some() { "scan" } else { "fixed" },
                            self.hyp,
                            self.hyp_dbg.el(),
                            self.hyp_dbg.failed,
                            self.hyp_dbg.fs_at.map(|x| (x * 1e3).round() / 1e3),
                            self.hyp_dbg.decodes.join(", "),
                            match self.hyp_dbg.hdr_at {
                                Some(h) => format!(", first header at {h:.3} s"),
                                None => String::new(),
                            },
                        );
                    }
                    self.hyp_dbg.ok += 1;
                    self.ok_frames += 1;
                    self.wd_ok += 1;
                    self.last_ok = Some(Instant::now());
                    self.frames_total += 1;
                }
                PacketResult::Failed => {
                    self.hyp_dbg.failed += 1;
                    self.failed_frames += 1;
                    self.wd_failed += 1;
                }
                PacketResult::BadHeader => self.frames_total += 1,
                PacketResult::BadPacket => {}
            }
        }
        // the PLS decoder's detections (one register read)
        let t = self.now_s();
        let pls_v = if self.pls_det.is_some() || self.wd.is_some() { self.hw.pls_data() } else { None };
        if let Some(v) = pls_v {
            if self.hyp_dbg.pls_n.is_some_and(|n| n != (v >> 16) as u16)
                && self.hyp_dbg.decodes.len() < 12
                && tracing::enabled!(tracing::Level::DEBUG)
            {
                self.hyp_dbg.pls_n = Some((v >> 16) as u16);
                let c = PlsDecode::from_reg(v);
                let el = self.hyp_dbg.el();
                self.hyp_dbg.decodes.push(format!("{:.3} {}{}{}", el, c.name(), if c.pilots { " p" } else { "" }, if c.short { " s" } else { "" }));
            }
            self.pls_header(v);
        }
        if let (Some(det), Some(v)) = (self.pls_det.as_mut(), pls_v) {
            let st = det.update(v, t);
            if st.decode.is_some_and(|(d, _)| !d.differs(self.hyp.modcod, self.hyp.pilots)) {
                self.pls_confirm = true;
            }
            match st.action {
                // a hint: the decode asks for another code
                Some(PlsAction::Configure { .. }) => self.pls_found = st.decode.map(|(d, _)| d),
                Some(PlsAction::Detected(d)) => self.pls_found = Some(d),
                _ => {}
            }
        }
        // (a detection of another code than the loaded one acts at once)
        let detection = match (&self.pls_found, &self.scanner) {
            (Some(d), Some(sc)) => d.to_modcod() != Some(sc.current.modcod) || d.pilots != sc.current.pilots,
            _ => false,
        };
        // while scanning, judge a hypothesis as soon as frames (or a new
        // PLS detection) come in
        let scanning = self.scanner.as_ref().is_some_and(|s| matches!(s.phase, Phase::Scanning { .. }));
        let lost = self.scanner.as_ref().is_some_and(|s| matches!(s.phase, Phase::Lost { .. }));
        let due = (scanning || lost) && Instant::now() >= self.next_scan;
        if (scanning && self.ok_frames + self.failed_frames > 0) || detection || due {
            self.next_scan = Instant::now() + SCAN_PERIOD;
            let fs = self.hw.status().fs_state & 3 == 2;
            if fs && self.hyp_dbg.fs_at.is_none() {
                self.hyp_dbg.fs_at = Some(self.hyp_dbg.el());
            }
            self.scan_update(fs)?;
        }
        let now = Instant::now();
        if now >= self.next_snap {
            let want = self.hub.subscribed(Stream::Constellation(self.sh.slot));
            self.next_snap = now + if want { STATUS_PERIOD } else { Duration::from_secs(1) };
            if self.hw.snapshot(false, &mut self.snap) {
                self.mer = if self.locked() { mer_db(&self.snap, self.hyp.modcod.psk8()) } else { None };
                if want {
                    let m = proto::constellation(self.sh.slot, self.const_seq, unix_us(), false, &self.snap);
                    self.const_seq = self.const_seq.wrapping_add(1);
                    self.hub.publish_latest(Stream::Constellation(self.sh.slot), Message::Binary(Bytes::from(m)));
                }
            }
        }
        if now >= self.next_status {
            self.next_status = now + STATUS_PERIOD;
            self.status_tick()?;
        }
        Ok(())
    }

    /// A PLS_DATA reading: a new confident decode of a code the core
    /// receives with the loaded pilots (the frame sync finds their headers;
    /// it tracks those of the loaded frame length) is a header for the scan's
    /// false-lock signature; one of the loaded code is the watchdog's header
    /// evidence (`watchdog.rs`: it defers the restart; a false lock on
    /// nearly identical frames may decode its wrong symbols consistently,
    /// as some code).
    fn pls_header(&mut self, v: u32) {
        let n = (v >> 16) as u16;
        if self.pls_prev == Some(n) {
            return;
        }
        self.pls_prev = Some(n);
        let d = PlsDecode::from_reg(v);
        if d.valid && d.confident && d.modcod != 0 {
            self.pls_run = if self.pls_run.0 == d.code() { (d.code(), self.pls_run.1 + 1) } else { (d.code(), 1) };
            self.pls_last = Some((d, self.pls_run.1));
            if d.short {
                self.pls_seen_short |= 1 << d.modcod;
            }
        }
        let header = d.valid && d.confident && d.receivable(self.psk8).is_some() && d.pilots == self.hyp.pilots;
        self.pls_decode |= header;
        if header && d.receivable(self.psk8) == Some(self.hyp.modcod) {
            self.wd_header = true;
            if self.hyp_dbg.hdr_at.is_none() {
                self.hyp_dbg.hdr_at = Some(self.hyp_dbg.el());
            }
        }
    }

    /// Feed the fixed-MODCOD watchdog (status period); restart the core
    /// when it says so.
    fn watchdog_update(&mut self, regs: &StatusRegs) -> Result<(), String> {
        let fs_locked = regs.fs_state & 3 == 2;
        let t = self.now_s();
        let o = WdObs {
            fs_locked,
            ok_frames: std::mem::take(&mut self.wd_ok),
            failed_frames: std::mem::take(&mut self.wd_failed),
            header: std::mem::take(&mut self.wd_header),
        };
        let Some(w) = self.wd.as_mut() else { return Ok(()) };
        let susp = w.suspect_s(t).unwrap_or(0.0);
        if !w.update(t, o) {
            return Ok(());
        }
        let (streak, next) = (w.streak(), w.timeout_s());
        let msg = format!(
            "false lock suspected: frame sync locked {susp:.1} s without a decoded frame or PLS header: restarting the receiver"
        );
        if streak == 1 {
            self.hub.event("info", &format!("rx{}", self.sh.slot), &msg);
        } else {
            tracing::info!(source = format!("rx{}", self.sh.slot), "{msg} (restart {streak} in a row, next after {next:.1} s)");
        }
        if tracing::enabled!(tracing::Level::DEBUG) {
            let p = regs.pls.map(|p| PlsStatus::decode(&p, self.sr));
            tracing::debug!(
                "watchdog: fs found {} flywheel {} lost {}, frames {} ldpc failed {}, PLS decodes {:?} data {:?} last {:?}",
                regs.fs_found,
                regs.fs_flywheel,
                regs.fs_lost,
                regs.frames,
                regs.ldpc_failed,
                p.map(|p| p.last.count),
                p.map(|p| p.data.count),
                p.map(|p| format!("{}{}{}", p.last.name(), if p.last.pilots { " p" } else { "" }, if p.last.confident { "" } else { " ?" })),
            );
        }
        self.load(self.hyp)
    }

    /// Feed the scan with what happened since the last call.
    fn scan_update(&mut self, fs_locked: bool) -> Result<(), String> {
        let pls = self.pls_found.take();
        let pls_confirm = std::mem::take(&mut self.pls_confirm);
        let pls_decode = std::mem::take(&mut self.pls_decode);
        let last = self.pls_last.take();
        let obs = Obs { fs_locked, ok_frames: self.ok_frames, failed_frames: self.failed_frames, pls, pls_confirm, pls_decode, last };
        self.ok_frames = 0;
        self.failed_frames = 0;
        let t = self.now_s();
        let slot = format!("rx{}", self.sh.slot);
        if let Some((was, restarts, was_mode, load)) = self.scanner.as_mut().map(|sc| (sc.phase, sc.restarts, sc.mode, sc.update(t, obs))) {
            if let Some(h) = load {
                let det = pls.is_some_and(|d| d.to_modcod() == Some(h.modcod) && d.pilots == h.pilots);
                let restart = self.scanner.as_ref().is_some_and(|sc| sc.restarts != restarts);
                self.load(h)?;
                let name = h.to_string();
                if restart {
                    let msg = format!("false lock suspected: frame sync locked without a decoded frame or PLS header: restarting {name}");
                    self.hub.event("info", &slot, &msg);
                } else if det {
                    self.hub.event("info", &slot, &format!("PLS hint: trying {name}"));
                }
            }
            let sc = self.scanner.as_ref().unwrap();
            if (was_mode, sc.mode) == (Mode::Headers, Mode::Sweep) && matches!(sc.phase, Phase::Scanning { .. }) {
                let msg = if sc.sweep_misread {
                    format!("PLS hint confirmed but its frames fail (a misread code): trying every MODCOD x pilots ({})", sc.count())
                } else {
                    format!(
                        "no usable PLS header in {} header search passes: trying every MODCOD x pilots ({})",
                        sc.status(t).map(|s| s.sweep_after).unwrap_or(0),
                        sc.count()
                    )
                };
                self.hub.event("info", &slot, &msg);
            }
            if sc.unsupported != self.pls_unsupported {
                self.pls_unsupported = sc.unsupported.clone();
                if let Some(u) = &self.pls_unsupported {
                    let what = if self.psk8 { "QPSK and 8PSK" } else { "QPSK, normal frames" };
                    self.hub.event("warn", &slot, &format!("PLS: {u} detected: not supported by this receiver ({what})"));
                }
            }
            match (was, sc.phase) {
                (Phase::Scanning { .. }, Phase::Locked) => {
                    let msg = format!("found {} after {:.1} s", sc.current, self.scan_started.elapsed().as_secs_f64());
                    self.hub.event("info", &slot, &msg);
                }
                (Phase::Lost { since }, Phase::Locked) => {
                    let msg = format!("locked again: {} ({:.1} s after the loss)", sc.current, t - since);
                    self.hub.event("info", &slot, &msg);
                }
                // a hint while locked or lost (the transmitter changed), or the
                // end of relock_s: a new scan
                (Phase::Lost { .. } | Phase::Locked, Phase::Scanning { .. }) => {
                    self.scan_started = Instant::now();
                    if sc.status(t).is_some_and(|s| !s.detected) {
                        self.hub.event("warn", &slot, "lock lost: scanning MODCOD again");
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn status_tick(&mut self) -> Result<(), String> {
        let regs = self.hw.status();
        let st = RxStatus::decode(&regs, self.sr);
        self.cur = Acc::of(&st, &regs);
        if self.ber_t.elapsed() >= Duration::from_secs(1) {
            self.ber_t = Instant::now();
            self.ber_val = self.ber.update(&regs);
        }
        let el = self.rate_t.elapsed().as_secs_f64();
        if el >= 1.0 {
            self.ts_pps = (self.ts.ts_packets - self.rate_ts) as f64 / el;
            self.frame_rate = (self.frames_total - self.rate_frames) as f64 / el;
            self.rate_t = Instant::now();
            self.rate_ts = self.ts.ts_packets;
            self.rate_frames = self.frames_total;
        }
        let fs_locked = regs.fs_state & 3 == 2;
        if fs_locked && self.hyp_dbg.fs_at.is_none() {
            self.hyp_dbg.fs_at = Some(self.hyp_dbg.el());
        }
        self.scan_update(fs_locked)?;
        self.watchdog_update(&regs)?;
        let slot = format!("rx{}", self.sh.slot);
        let locked = self.locked();
        if locked != self.was_locked {
            self.was_locked = locked;
            // (the discontinuity of a re-acquisition was flagged with its first frame)
            if locked {
                self.locked_at = Some(Instant::now());
                if self.scanner.is_none() {
                    self.hub.event("info", &slot, &format!("locked {}", self.hyp.modcod));
                }
            } else {
                self.hub.event("warn", &slot, "lock lost");
            }
        }
        self.ts.tick();
        *self.sh.media_stats.lock().unwrap() = self.ts.stats_json();
        let v = self.status_json(&st, fs_locked, locked);
        let s = v.to_string();
        *self.sh.status.lock().unwrap() = v;
        self.hub.publish_latest(Stream::Status(self.sh.slot), Message::Text(s.into()));
        Ok(())
    }

    fn state(&self, fs_locked: bool, locked: bool) -> &'static str {
        if locked {
            return "locked";
        }
        match self.scanner.as_ref().map(|s| s.phase) {
            Some(Phase::Scanning { .. }) => "searching_modcod",
            Some(Phase::Lost { .. }) => "lost",
            _ if fs_locked => "acquiring",
            _ if self.locked_at.is_some() => "lost",
            _ => "searching",
        }
    }

    fn status_json(&self, st: &RxStatus, fs_locked: bool, locked: bool) -> Value {
        let t = self.now_s();
        let c = self.acc.add(&self.cur);
        let udp = self.ts.udp.as_ref();
        let opt = |x: f64| if fs_locked { num(round(x, 2)) } else { Value::Null };
        json!({
            "type": "rx.status",
            "slot": self.sh.slot,
            "time": round(unix_time(), 3),
            "running": true,
            "available": true,
            "state": self.state(fs_locked, locked),
            "fs_state": st.fs_state,
            "locked": locked,
            "modcod": self.hyp.modcod.name(),
            "pilots": self.hyp.pilots,
            "short": self.hyp.modcod.short(),
            "modcod_auto": self.scanner.is_some(),
            "scan": self.scanner.as_ref().and_then(|s| s.status(t)).map(|s| json!({
                "index": s.index, "count": s.count, "pass": s.pass, "modcod": s.modcod,
                "pilots": s.pilots, "short": s.short, "dwell_s": round(s.dwell_s, 3), "elapsed_s": round(s.elapsed_s, 3),
                "pls": s.pls, "detected": s.detected, "unsupported": s.unsupported,
                "mode": s.mode, "quiet_passes": s.quiet_passes, "sweep_after": s.sweep_after,
                "last_decode": s.last_decode.map(|d| json!({
                    "modcod": d.modcod, "pilots": d.pilots, "short": d.short, "supported": d.supported,
                    "confident": d.confident, "run": d.run, "age_s": round(d.age_s, 2),
                })),
            })),
            "pls": st.pls.as_ref().map(|p| self.pls_json(p, st.freq_hz, fs_locked)),
            "sym_rate": round(self.sr, 3),
            "sym_rate_config": self.cfg.sym_rate,
            "decimation": {"cic": self.decim.0, "fir": self.decim.1, "total": self.decim.0 * self.decim.1,
                           "text": format!("{} x {}", self.decim.0, self.decim.1)},
            "offset_hz": self.cfg.offset_hz,
            "offset_applied_hz": round(-(self.corr_finc as i32 as f64) / 4294967296.0 * self.sh.adc_rate, 3),
            "lnb_correction_hz": round(self.corr, 3),
            "beacon": self.sh.beacon.get().map(|b| b.summary()),
            "freq_hz": opt(st.freq_hz),
            "esn0_db": if fs_locked && st.esn0_db < 98.0 { num(round(st.esn0_db, 2)) } else { Value::Null },
            "mer_db": self.mer.filter(|_| locked).map(|m| round(m, 2)),
            "ber_pre": num(self.ber_val.0),
            "ber_post": num(self.ber_val.1),
            "agc_gain": num(round(st.agc_gain, 3)),
            "frame_rate": round(self.frame_rate, 2),
            "ts_rate_pps": round(self.ts_pps, 1),
            "ts_bitrate": (self.ts_pps * 188.0 * 8.0).round(),
            "counters": {
                "frames": c.frames, "ldpc_frames": c.ldpc_frames, "ldpc_failed": c.ldpc_failed,
                "bch_corrected": c.bch_corrected, "bch_failed": c.bch_failed, "pkt_dropped": c.pkt_dropped,
                "fs_found": c.fs_found, "fs_flywheel": c.fs_flywheel, "fs_lost": c.fs_lost,
                "carrier_acq": c.carrier_acq, "false_lock": c.false_lock, "retype": c.retype,
                "overflows": c.overflows,
                "watchdog": self.wd.as_ref().map(|w| w.fires).unwrap_or(0) + self.scanner.as_ref().map(|s| s.restarts).unwrap_or(0),
                "bad": self.trk_bad + self.tracker.bad,
                "lost": self.trk_lost + self.tracker.lost,
                "crc_errors": self.trk_crc + self.tracker.deframer.stats.crc_errors,
                "ts_packets": self.ts.ts_packets,
                "ts_cc_errors": self.ts.cc_errors(),
                "discontinuities": self.ts.discontinuities,
                "udp_datagrams": udp.map(|u| u.datagrams).unwrap_or(0),
                "udp_errors": udp.map(|u| u.errors).unwrap_or(0),
                "stale": self.hw.stale(),
            },
            "llrq": st.llrq.map(|q| {
                let cfg = self.hw.llrq_cfg().unwrap_or(0);
                json!({
                    "frames": q.frames, "depth": q.depth, "depth_max": q.depth_max, "dropped": c.llrq_dropped,
                    "axi_errors": q.axi_errors, "qhi": (cfg >> 8) & 0x3F, "max_it_lo": (cfg >> 16) & 0x3F,
                })
            }),
            "service": self.ts.service().map(|(n, p)| json!({"name": n, "provider": p})),
            "error": null,
        })
    }

    /// The PLS decoder's status (api.md 3.3 `pls`).
    fn pls_json(&self, p: &PlsStatus, carrier_freq_hz: f64, fs_locked: bool) -> Value {
        let dec = |d: &PlsDecode| {
            json!({
                "modcod": d.name(), "pilots": d.pilots, "short": d.short, "supported": d.receivable(self.psk8).is_some(),
                "confident": d.confident, "carrier": d.carrier, "grid": d.grid,
            })
        };
        let data = p.data.valid.then(|| {
            let mut v = dec(&p.data);
            v["matches"] = json!(!p.data.differs(self.hyp.modcod, self.hyp.pilots));
            v
        });
        let seen: Vec<&str> = (0..32).filter(|m| p.seen >> m & 1 != 0).map(|m| PLS_NAMES[m]).collect();
        let seen_short: Vec<&str> = (0..32).filter(|m| self.pls_seen_short >> m & 1 != 0).map(|m| PLS_NAMES[m]).collect();
        // the signal's frequency from the DDC by the last confident decode
        // (the carrier's estimate if it used it: valid only while frame sync is locked)
        let freq = p.signal_freq_hz(carrier_freq_hz).filter(|_| !p.last.carrier || fs_locked);
        json!({
            "data": data,
            "last": p.last.valid.then(|| dec(&p.last)),
            "data_decodes": p.data.count,
            "decodes": p.last.count,
            "freq_hz": freq.map(|f| round(f, 1)),
            "best": p.best,
            "second": p.second,
            "diff_modcod": p.diff_modcod,
            "diff_pilots": p.diff_pilots,
            "skipped": p.skipped,
            "seen": seen,
            "seen_short": seen_short,
        })
    }

    /// Leave the core idle.
    fn finish(&mut self) {
        self.ts.flush();
        self.hw.stop();
        if let Some(b) = self.sh.beacon.get() {
            b.rx_running[self.sh.slot as usize % 2].store(false, Ordering::Relaxed);
        }
    }
}

/// DDC_FINC for a signal at `offset_hz` from the LO (the DDC removes it).
pub fn ddc_finc(offset_hz: f64, adc_rate: f64) -> u32 {
    ((-offset_hz / adc_rate * 4294967296.0).round() as i64) as u32
}

/// The code (MODCOD and frame size) and pilots a slot reports (for tests).
pub fn status_modcod(v: &Value) -> Option<(Modcod, bool)> {
    let m: Modcod = v["modcod"].as_str()?.parse().ok()?;
    Some((m.with_short(v["short"].as_bool().unwrap_or(false))?, v["pilots"].as_bool()?))
}
