//! The narrowband transmitter: one std thread ("nbtx") that owns the iqtx
//! core and the DAC while armed or on air, the state machine of DATV
//! transmit (off / armed / on air, confirmation nonce, heartbeat, hard
//! timeout, arm timeout; [`crate::tx::slot`]) and the pacing: every 5 ms
//! it tops the core's ring up to [`LEAD_S`] of samples, made for the time
//! they will be on air.
//!
//! PA gating (CW, FT8 / FT4): the on-air attenuation is set when the first
//! keyed samples are queued (they reach the DAC [`LEAD_S`] later) and the
//! idle attenuation again `gate_hang_s` after the last keyed sample went
//! out; SSB and the tones keep the on-air attenuation while on air.

use super::driver::{IqTxFactory, IqTxHw, IqTxSetup, IqTxStatus};
use super::source::{Chain, Inputs, Levels};
use super::{NbTxCfg, NbTxConfig, NbTxMode, NCO_MAX_HZ};
use crate::config::TX_ATTEN_MAX;
use crate::dac::{DacGuard, DacOwner};
use crate::hub::Hub;
use crate::radio::{Radio, TxRf};
use crate::tx::slot::{Control, TxError, TxState};
use crate::util::{round, unix_time};
use axum::extract::ws::Message;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Samples kept queued in the core's ring ahead of the DAC, s.
pub const LEAD_S: f64 = 0.06;
pub const STATUS_PERIOD: Duration = Duration::from_millis(200);
/// Latest-only key of `nbtx.status` in the controller's queue.
pub const NBTX_STATUS_KEY: u32 = 0x620;

/// What the API reads.
pub struct NbTxShared {
    pub available: bool,
    pub fs: f64,
    pub cfg: Mutex<NbTxCfg>,
    pub state: Mutex<TxState>,
    pub ctrl: Mutex<Control>,
    pub heartbeat_us: AtomicI64,
    pub status: Mutex<Value>,
    pub inputs: Inputs,
    pub error: Mutex<Option<String>>,
    pub dac: Arc<DacOwner>,
    /// The core's input rate (known once it was opened; 48 kS/s expected).
    pub rate: Mutex<Option<f64>>,
}

impl NbTxShared {
    pub fn state(&self) -> TxState {
        *self.state.lock().unwrap()
    }

    pub fn controller(&self) -> Option<u64> {
        self.ctrl.lock().unwrap().controller
    }

    pub fn config(&self) -> NbTxConfig {
        self.cfg.lock().unwrap().tx.clone()
    }

    pub fn limits_json(&self) -> Value {
        let c = self.cfg.lock().unwrap();
        json!({"band_min_hz": c.band_min_hz, "band_max_hz": c.band_max_hz, "atten_max_db": TX_ATTEN_MAX,
               "idle_atten_db": c.idle_atten_db, "nco_max_hz": NCO_MAX_HZ, "xpdr_offset_hz": c.xpdr_offset_hz,
               "gate_hang_s": c.gate_hang_s, "arm_timeout_s": c.arm_timeout_s,
               "modes": NbTxMode::ALL.map(|m| m.as_str()), "mic_rate": super::source::MIC_RATE,
               "cw_wpm": [5, 60], "level_db": [-40, 0]})
    }

    /// The object of `GET /api/nbtx`.
    pub fn json(&self) -> Value {
        let c = self.ctrl.lock().unwrap().clone();
        let cfg = self.config();
        let (lo, hi) = cfg.rf_range();
        json!({
            "available": self.available, "state": self.state().as_str(),
            "controller": c.controller, "reason": c.reason,
            "dac_owner": self.dac.owner(),
            "rate": *self.rate.lock().unwrap(),
            "config": cfg, "rf_range_hz": [lo, hi],
            "limits": self.limits_json(),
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

pub struct NbTx {
    pub shared: Arc<NbTxShared>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn gone() -> TxError {
    TxError::new(503, "unavailable", "narrowband transmitter thread gone")
}

impl NbTx {
    pub fn new(cfg: NbTxCfg, fs: f64, hub: Arc<Hub>, radio: Arc<dyn Radio>, dac: Arc<DacOwner>, factory: Option<IqTxFactory>) -> NbTx {
        let available = factory.is_some() && cfg.enabled;
        let shared = Arc::new(NbTxShared {
            available,
            fs,
            inputs: Inputs::new(&cfg.tx),
            cfg: Mutex::new(cfg),
            state: Mutex::new(TxState::Off),
            ctrl: Mutex::new(Control::default()),
            heartbeat_us: AtomicI64::new(0),
            status: Mutex::new(Value::Null),
            error: Mutex::new(None),
            dac,
            rate: Mutex::new(None),
        });
        *shared.status.lock().unwrap() = off_status(&shared);
        let (tx, thread) = match factory.filter(|_| available) {
            Some(f) => {
                let (tx, rx) = mpsc::channel();
                let sh = shared.clone();
                let t = std::thread::Builder::new().name("nbtx".into()).spawn(move || thread_main(sh, hub, radio, f, rx)).expect("spawn nbtx thread");
                (Some(tx), Some(t))
            }
            None => (None, None),
        };
        NbTx { shared, tx: Mutex::new(tx), thread: Mutex::new(thread) }
    }

    fn send(&self, c: Cmd) -> Result<(), TxError> {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.send(c).map_err(|_| gone()),
            None if !self.shared.cfg.lock().unwrap().enabled => Err(TxError::new(
                409,
                "unavailable",
                "narrowband transmit is disabled on this station ([nbtx] enabled = false in the daemon's config file)",
            )),
            None => Err(TxError::new(409, "unavailable", "narrowband transmit is not available (no iqtx core in this bitstream)")),
        }
    }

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

    pub async fn off(&self, reason: &str) -> Result<(), TxError> {
        let (t, r) = tokio::sync::oneshot::channel();
        self.send(Cmd::Off { reason: reason.into(), reply: Some(t) })?;
        r.await.map_err(|_| gone())
    }

    pub fn off_nowait(&self, reason: &str) {
        let _ = self.send(Cmd::Off { reason: reason.into(), reply: None });
    }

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

    /// A new configuration (validated against the band here). On air the
    /// mode cannot change (release first); frequency, levels, speeds and
    /// tones apply at once.
    pub async fn configure(&self, cfg: NbTxConfig) -> Result<(), TxError> {
        let band = self.shared.cfg.lock().unwrap().band();
        cfg.validate(band).map_err(|e| TxError::new(400, "invalid", e))?;
        if self.shared.state() == TxState::OnAir && cfg.mode != self.shared.config().mode {
            return Err(TxError::new(409, "on_air", "the mode changes only while not on air (release first)"));
        }
        self.shared.cfg.lock().unwrap().tx = cfg.clone();
        self.shared.inputs.configure(&cfg);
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

impl Drop for NbTx {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn off_status(sh: &NbTxShared) -> Value {
    let c = sh.ctrl.lock().unwrap().clone();
    json!({"type": "nbtx.status", "time": round(unix_time(), 3), "available": sh.available,
           "state": sh.state().as_str(), "controller": c.controller, "reason": c.reason, "arm_expires_in_s": null,
           "dac_owner": sh.dac.owner(), "error": sh.error.lock().unwrap().clone()})
}

/// The thread's state while armed / on air.
struct Run {
    hw: Box<dyn IqTxHw>,
    _dac: DacGuard,
    lo_hz: f64,
    rate: f64,
    chain: Option<Chain>,
    pa_on: bool,
    /// UTC when the last keyed sample is on air.
    last_keyed: f64,
    /// Ring writes that were not taken whole.
    short_writes: u64,
    iq: Vec<i16>,
}

struct Thread {
    sh: Arc<NbTxShared>,
    hub: Arc<Hub>,
    radio: Arc<dyn Radio>,
    factory: IqTxFactory,
    run: Option<Run>,
    next_status: Instant,
    levels: Levels,
}

fn thread_main(sh: Arc<NbTxShared>, hub: Arc<Hub>, radio: Arc<dyn Radio>, factory: IqTxFactory, rx: mpsc::Receiver<Cmd>) {
    let mut t = Thread { sh, hub, radio, factory, run: None, next_status: Instant::now(), levels: Levels::default() };
    loop {
        let timeout = match t.sh.state() {
            TxState::OnAir => Duration::from_millis(5),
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
            t.hub.event("error", "nbtx", &format!("narrowband transmitter error: {e}"));
            t.off("error");
        }
        if Instant::now() >= t.next_status {
            t.next_status = Instant::now() + if t.sh.state() == TxState::Off { Duration::from_secs(1) } else { STATUS_PERIOD };
            t.status_tick();
        }
    }
}

impl Thread {
    fn to_controller(&self, v: &Value) {
        if let Some(c) = self.sh.controller().and_then(|c| self.hub.get(c)) {
            c.send_control(Message::Text(v.to_string().into()));
        }
    }

    fn set_state(&mut self, s: TxState, reason: &str) {
        let ctl = self.sh.controller();
        self.set_state_to(s, reason, ctl);
    }

    fn set_state_to(&mut self, s: TxState, reason: &str, ctl: Option<u64>) {
        let old = std::mem::replace(&mut *self.sh.state.lock().unwrap(), s);
        self.sh.ctrl.lock().unwrap().reason = reason.to_string();
        if old == s {
            return;
        }
        let v = json!({"type": "nbtx.state", "state": s.as_str(), "previous": old.as_str(), "reason": reason,
                       "controller": self.sh.controller(), "mode": self.sh.config().mode.as_str(), "time": round(unix_time(), 3)});
        let m = Message::Text(v.to_string().into());
        self.hub.broadcast(m.clone());
        if let Some(c) = ctl.and_then(|c| self.hub.get(c)) {
            // the uplink connection is not on the broadcast list
            if c.uplink {
                c.send_control(m);
            }
        }
        let level = if ["error", "heartbeat", "timeout", "disconnected"].contains(&reason) { "warn" } else { "info" };
        self.hub.event(level, "nbtx", &format!("{} -> {} ({reason})", old.as_str(), s.as_str()));
        self.next_status = Instant::now();
    }

    fn idle_atten(&self) -> f64 {
        self.sh.cfg.lock().unwrap().idle_atten_db
    }

    fn rf(&self, lo: f64, atten: f64) -> TxRf {
        TxRf { fs: self.sh.fs, lo_hz: lo, atten_db: atten, dac_pl: true }
    }

    fn arm(&mut self, client: u64, force: bool) -> Result<Value, TxError> {
        let all = self.sh.cfg.lock().unwrap().clone();
        let c = all.tx.clone();
        c.validate(all.band()).map_err(|e| TxError::new(400, "invalid", e))?;
        let cur = self.sh.controller();
        if self.sh.state() != TxState::Off && cur != Some(client) {
            if !force {
                return Err(TxError::new(409, "busy", format!("nbtx is controlled by client {}", cur.unwrap_or(0))));
            }
            self.off("taken over");
        }
        if self.run.is_none() {
            let dac = self.sh.dac.acquire("nbtx").map_err(|e| TxError::new(409, "busy", e))?;
            let hw = (self.factory)().map_err(|e| TxError::new(409, "busy", e))?;
            let rate = hw.rate();
            // checks the rate before anything goes out
            Chain::new(&c, rate).map_err(|e| TxError::new(503, "hardware", e))?;
            *self.sh.rate.lock().unwrap() = Some(rate);
            self.run = Some(Run { hw, _dac: dac, lo_hz: c.tx_lo_hz(), rate, chain: None, pa_on: false, last_keyed: 0.0, short_writes: 0, iq: Vec::new() });
        } else if let Some(r) = self.run.as_mut() {
            r.hw.stop();
            r.chain = None;
        }
        let lo = c.tx_lo_hz();
        let _ = self.radio.tx_atten(all.idle_atten_db);
        if let Err(e) = self.radio.tx_apply(&self.rf(lo, all.idle_atten_db)) {
            self.run = None;
            return Err(TxError::new(503, "radio", e));
        }
        if let Some(r) = self.run.as_mut() {
            r.lo_hz = lo;
            r.pa_on = false;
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
        let (rlo, rhi) = c.rf_range();
        Ok(json!({
            "nonce": nonce, "expires_in": all.arm_timeout_s,
            "summary": {
                "freq_hz": c.freq_hz, "mode": c.mode.as_str(), "rf_low_hz": rlo, "rf_high_hz": rhi,
                "downlink_hz": c.freq_hz + all.xpdr_offset_hz,
                "tx_lo_hz": lo, "offset_hz": c.offset_hz, "atten_db": c.atten_db, "level_db": c.level_db,
                "timeout_s": c.timeout_s, "heartbeat_s": c.heartbeat_s,
                "band_min_hz": all.band_min_hz, "band_max_hz": all.band_max_hz, "arm_timeout_s": all.arm_timeout_s,
                "pa_gating": c.mode.gated(),
            },
        }))
    }

    fn check_controller(&self, client: u64) -> Result<(), TxError> {
        match self.sh.controller() {
            Some(c) if c == client => Ok(()),
            Some(c) => Err(TxError::new(409, "busy", format!("nbtx is controlled by client {c}"))),
            None => Err(TxError::new(409, "not_armed", "arm first (nbtx.arm)")),
        }
    }

    fn go_on_air(&mut self, client: u64, confirm: &str) -> Result<(), TxError> {
        self.check_controller(client)?;
        let nonce = self.sh.ctrl.lock().unwrap().nonce.clone();
        if nonce.as_deref() != Some(confirm) {
            return Err(TxError::new(403, "not_confirmed", "the confirmation does not match the arm (nbtx.armed nonce)"));
        }
        if self.sh.state() == TxState::OnAir {
            return Ok(());
        }
        let all = self.sh.cfg.lock().unwrap().clone();
        let c = all.tx.clone();
        c.validate(all.band()).map_err(|e| TxError::new(400, "invalid", e))?;
        if let Err(e) = self.start(&c) {
            self.stop_core();
            return Err(TxError::new(503, "hardware", e));
        }
        self.sh.ctrl.lock().unwrap().on_air_since = Some(Instant::now());
        self.sh.heartbeat_us.store(crate::proto::mono_us(), Ordering::SeqCst);
        self.set_state(TxState::OnAir, &format!("on air: {}", c.mode.as_str()));
        Ok(())
    }

    /// Start the core and the chain for `c`.
    fn start(&mut self, c: &NbTxConfig) -> Result<(), String> {
        let fs = self.sh.fs;
        let r = self.run.as_mut().ok_or("not armed")?;
        // the arm's LO, unless the dial moved beyond the NCO's reach
        if (c.freq_hz - r.lo_hz).abs() > NCO_MAX_HZ {
            r.lo_hz = c.tx_lo_hz();
        }
        let lo = r.lo_hz;
        let chain = Chain::new(c, r.rate)?;
        r.hw.stop();
        r.hw.start(&IqTxSetup { fs, nco_hz: c.freq_hz - lo, gain: 1.0 })?;
        r.chain = Some(chain);
        r.pa_on = !c.mode.gated();
        r.last_keyed = 0.0;
        self.sh.inputs.mic.lock().unwrap().clear();
        let idle = self.idle_atten();
        self.radio.tx_apply(&self.rf(lo, idle))?;
        if !c.mode.gated() {
            self.radio.tx_atten(c.atten_db)?;
        }
        Ok(())
    }

    /// Core stopped, idle attenuation.
    fn stop_core(&mut self) {
        if let Some(r) = self.run.as_mut() {
            r.hw.stop();
            r.chain = None;
            r.pa_on = false;
        }
        let events = {
            let mut f = self.sh.inputs.ft8.lock().unwrap();
            f.abort();
            f.take_events()
        };
        for e in events {
            self.to_controller(&e);
        }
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
            self.run = None; // closes the core and gives the DAC back
            self.sh.inputs.cw.lock().unwrap().clear();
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
        let all = self.sh.cfg.lock().unwrap().clone();
        let c = all.tx.clone();
        let st = self.sh.state();
        let Some(r) = self.run.as_mut() else {
            return Ok(());
        };
        match st {
            TxState::Off => Ok(()),
            TxState::Armed => {
                r.lo_hz = c.tx_lo_hz();
                let lo = r.lo_hz;
                self.radio.tx_apply(&self.rf(lo, all.idle_atten_db)).map_err(|e| TxError::new(503, "radio", e))
            }
            TxState::OnAir => {
                let mut retune = false;
                if (c.freq_hz - r.lo_hz).abs() > NCO_MAX_HZ {
                    r.lo_hz = c.tx_lo_hz();
                    retune = true;
                }
                r.hw.set_nco(c.freq_hz - r.lo_hz);
                if let Some(ch) = r.chain.as_mut() {
                    ch.configure(&c).map_err(|e| TxError::new(400, "invalid", e))?;
                }
                let (lo, pa) = (r.lo_hz, r.pa_on);
                let atten = if pa { c.atten_db } else { all.idle_atten_db };
                if retune {
                    self.radio.tx_apply(&self.rf(lo, atten)).map_err(|e| TxError::new(503, "radio", e))?;
                } else {
                    self.radio.tx_atten(atten).map_err(|e| TxError::new(503, "radio", e))?;
                }
                Ok(())
            }
        }
    }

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

    /// Top the ring up, follow the PA gate.
    fn step(&mut self) -> Result<(), String> {
        if self.sh.state() != TxState::OnAir {
            return Ok(());
        }
        let (atten, idle, hang) = {
            let c = self.sh.cfg.lock().unwrap();
            (c.tx.atten_db, c.idle_atten_db, c.gate_hang_s)
        };
        let Some(r) = self.run.as_mut() else {
            return Ok(());
        };
        let Some(ch) = r.chain.as_mut() else {
            return Ok(());
        };
        let q = r.hw.queued();
        let lead = (LEAD_S * r.rate) as usize;
        let now = unix_time();
        let mut keyed_now = false;
        if q < lead {
            // whole 64-byte blocks of the ring (16 pairs)
            let f = ch.factor();
            let unit = 16 / f;
            let n12 = ((lead - q).div_ceil(f)).div_ceil(unit) * unit;
            let t_air = now + q as f64 / r.rate;
            r.iq.clear();
            let active = ch.produce(n12, t_air, &self.sh.inputs, &mut r.iq);
            let n = r.hw.write(&r.iq)?;
            if n * 2 < r.iq.len() {
                r.short_writes += 1;
            }
            if active {
                r.last_keyed = t_air + n12 as f64 / plutosat_dsp::nbmod::FS_BB;
                keyed_now = true;
            }
        }
        let gated = ch.mode.gated();
        let events = if matches!(ch.mode, NbTxMode::Ft8 | NbTxMode::Ft4) { self.sh.inputs.ft8.lock().unwrap().take_events() } else { Vec::new() };
        if gated {
            if keyed_now && !r.pa_on {
                r.pa_on = true;
                self.radio.tx_atten(atten)?;
            } else if r.pa_on && !keyed_now && now > r.last_keyed + hang {
                r.pa_on = false;
                self.radio.tx_atten(idle)?;
            }
        }
        for e in events {
            self.to_controller(&e);
            if e["type"] == "nbtx.ft8_tx" {
                self.hub.event("info", "nbtx", &format!("{} TX {}", e["mode"].as_str().unwrap_or(""), e["text"].as_str().unwrap_or("")));
            }
        }
        Ok(())
    }

    fn status_tick(&mut self) {
        let st = self.sh.state();
        let v = if st == TxState::Off { off_status(&self.sh) } else { self.on_air_status(st) };
        *self.sh.status.lock().unwrap() = v.clone();
        if let Some(c) = self.sh.controller().and_then(|c| self.hub.get(c)) {
            c.send_latest_key(NBTX_STATUS_KEY, Message::Text(v.to_string().into()));
        }
    }

    fn on_air_status(&mut self, st: TxState) -> Value {
        let all = self.sh.cfg.lock().unwrap().clone();
        let c = all.tx.clone();
        let ctl = self.sh.ctrl.lock().unwrap().clone();
        let now = unix_time();
        let (hw, queued, lo, pa, short, rate) = match self.run.as_mut() {
            Some(r) => {
                if let Some(ch) = r.chain.as_mut() {
                    self.levels = ch.take_levels();
                } else {
                    self.levels = Levels::default();
                }
                (r.hw.status(), r.hw.queued(), r.lo_hz, r.pa_on, r.short_writes, r.rate)
            }
            None => (IqTxStatus::default(), 0, 0.0, false, 0, 0.0),
        };
        let db = |x: f32| {
            if x > 0.0 {
                json!(round(20.0 * x.log10() as f64, 1))
            } else {
                Value::Null
            }
        };
        let on_air_s = ctl.on_air_since.map(|t| t.elapsed().as_secs_f64());
        let arm_left = match (st, ctl.armed_at) {
            (TxState::Armed, Some(t)) => Some(round((all.arm_timeout_s - t.elapsed().as_secs_f64()).max(0.0), 1)),
            _ => None,
        };
        let hb_age = (crate::proto::mono_us() - self.sh.heartbeat_us.load(Ordering::SeqCst)) as f64 / 1e6;
        let mic = {
            let m = self.sh.inputs.mic.lock().unwrap();
            json!({"buffer_ms": round(m.level_ms(), 1), "target_ms": c.mic_buffer_ms, "stats": m.stats})
        };
        let cw = {
            let k = self.sh.inputs.cw.lock().unwrap();
            let (sent, total) = k.sent();
            json!({"pending": k.pending(), "current": k.current(), "sent": sent, "sent_total": total,
                   "pending_s": round(k.pending_s(), 2), "keyed": k.keyed(), "wpm": c.cw_wpm})
        };
        let ft8 = self.sh.inputs.ft8.lock().unwrap().json(now);
        let (rlo, rhi) = c.rf_range();
        json!({
            "type": "nbtx.status", "time": round(now, 3), "available": true,
            "state": st.as_str(), "controller": ctl.controller, "reason": ctl.reason, "mode": c.mode.as_str(),
            "freq_hz": c.freq_hz, "rf_range_hz": [rlo, rhi], "downlink_hz": c.freq_hz + all.xpdr_offset_hz,
            "tx_lo_hz": lo, "nco_hz": c.freq_hz - lo,
            "atten_db": if st == TxState::OnAir && pa { c.atten_db } else { all.idle_atten_db },
            "pa": if st == TxState::OnAir && pa { "on" } else { "idle" },
            "level_db": c.level_db,
            "levels": {"mic_peak_db": db(self.levels.mic_peak), "out_peak_db": db(self.levels.out_peak),
                       "limiter_db": round(self.levels.limit_db as f64, 1), "compressor_db": round(self.levels.comp_db as f64, 1),
                       "mic_clipping": self.levels.mic_peak > 1.0},
            "on_air_s": on_air_s.map(|s| round(s, 1)),
            "timeout_left_s": on_air_s.map(|s| round((c.timeout_s - s).max(0.0), 1)),
            "arm_expires_in_s": arm_left,
            "heartbeat_age_s": round(hb_age, 2),
            "core": {"rate": rate, "queued_ms": if rate > 0.0 { round(queued as f64 / rate * 1e3, 1) } else { 0.0 },
                     "written": hw.written, "read": hw.read, "underruns": hw.underruns, "short_writes": short, "version": hw.version},
            "mic": mic, "cw": cw, "ft8": ft8,
            "radio": self.radio.tx_state(),
            "error": self.sh.error.lock().unwrap().clone(),
        })
    }
}
