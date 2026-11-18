//! QO-100 beacon lock: the LNB's free-running crystal moves every downlink
//! signal by the same slowly drifting amount; a narrowband channel of its
//! own, parked on a beacon of the narrowband transponder, measures that
//! shift, and every receiver takes it out (api.md section 6.7).
//!
//! * [`est`]: the estimator (averaged periodograms, a template per beacon
//!   modulation, an interpolated peak);
//! * [`lp`]: the loop (alpha-beta filter, lock states, the rate-limited
//!   ramp of the correction);
//! * [`Tracker`]: estimator + loop for one channel (owned by the narrowband
//!   thread, [`crate::nb`], which opens the channel, feeds it and applies the
//!   correction to its channels);
//! * [`Shared`]: what the API, the DATV slots and the spectrum read: the
//!   correction applied, the status;
//! * [`sim`]: the simulated LNB's drift of `--sim`.
//!
//! The correction `c` is the beacon's IF minus its nominal IF: a station
//! at dial frequency f is received at IF f + c. Receive only: transmit
//! frequencies are never corrected (the uplink does not pass the LNB).

pub mod est;
pub mod lp;
pub mod sim;

use crate::util::round;
use est::{Analyzer, Meas, Modulation};
use lp::{LockState, Loop, LoopCfg};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// The beacons of AMSAT-DL's narrowband plan (downlink Hz, modulation).
pub const BEACONS: [(&str, f64, &str); 3] =
    [("lower", 10489.500e6, "fsk"), ("centre", 10489.750e6, "bpsk"), ("upper", 10490.000e6, "fsk")];

/// `[beacon]`: the beacon lock (api.md 6.7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BeaconCfg {
    /// Track the beacon and correct the receivers.
    pub enabled: bool,
    /// "lower" (CW, 10489.500 MHz), "centre" (400 bit/s BPSK, 10489.750
    /// MHz), "upper" (CW, 10490.000 MHz) or "custom" (`freq_hz`,
    /// `modulation`).
    pub beacon: String,
    /// Custom beacon: its nominal frequency, IF Hz (downlink - lnb_lo_hz).
    pub freq_hz: f64,
    /// Custom beacon: "carrier" (unmodulated or on-off keyed), "fsk" (F1A,
    /// `fsk_shift_hz`) or "bpsk".
    pub modulation: String,
    /// F1A beacons: the other tone relative to the nominal one, Hz.
    pub fsk_shift_hz: f64,
    /// Loop time constant, s.
    pub time_constant_s: f64,
    /// Tracking: averaging per measurement, s, and the span searched
    /// around the prediction, +-Hz.
    pub avg_s: f64,
    pub track_hz: f64,
    /// Search: averaging per attempt, s, and the span searched around the
    /// nominal frequency (plus the last correction), +-Hz.
    pub search_avg_s: f64,
    pub search_hz: f64,
    /// Largest step of the correction per 10 ms, Hz (drift and catch-up
    /// together; 0.05: 5 Hz/s).
    pub max_step_hz: f64,
    /// How fast the correction catches up with the estimate (on top of
    /// the drift it follows anyway), Hz/s.
    pub slew_hz_s: f64,
    /// The correction moves once it is this far from the estimate, Hz.
    pub hysteresis_hz: f64,
    /// Largest correction, +-Hz.
    pub max_correction_hz: f64,
    /// Measurements below this SNR (dB per bin of the estimator) count as
    /// misses.
    pub min_snr_db: f64,
    /// Without a good measurement for this long: search again, s.
    pub lost_s: f64,
    /// Correct the DATV receive slots too.
    pub apply_datv: bool,
}

impl Default for BeaconCfg {
    fn default() -> Self {
        BeaconCfg {
            enabled: false,
            beacon: "centre".into(),
            freq_hz: 739.75e6,
            modulation: "bpsk".into(),
            fsk_shift_hz: -400.0,
            time_constant_s: 20.0,
            avg_s: 1.0,
            track_hz: 200.0,
            search_avg_s: 2.0,
            search_hz: 10000.0,
            max_step_hz: 0.05,
            slew_hz_s: 0.5,
            hysteresis_hz: 0.25,
            max_correction_hz: 20000.0,
            min_snr_db: 10.0,
            lost_s: 60.0,
            apply_datv: true,
        }
    }
}

impl BeaconCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !["lower", "centre", "upper", "custom"].contains(&self.beacon.as_str()) {
            return Err(format!("beacon '{}' (lower, centre, upper or custom)", self.beacon));
        }
        if !["carrier", "fsk", "bpsk"].contains(&self.modulation.as_str()) {
            return Err(format!("modulation '{}' (carrier, fsk or bpsk)", self.modulation));
        }
        if !(1e6..=6e9).contains(&self.freq_hz) {
            return Err(format!("freq_hz {} outside 1 MHz .. 6 GHz", self.freq_hz));
        }
        if !(50.0..=2000.0).contains(&self.fsk_shift_hz.abs()) {
            return Err(format!("fsk_shift_hz {} (50 .. 2000 Hz either way)", self.fsk_shift_hz));
        }
        let range = |name: &str, v: f64, lo: f64, hi: f64| {
            if (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{name} {v} outside {lo} .. {hi}"))
            }
        };
        range("time_constant_s", self.time_constant_s, 1.0, 3600.0)?;
        range("avg_s", self.avg_s, 0.3, 10.0)?;
        range("track_hz", self.track_hz, 10.0, 1000.0)?;
        range("search_avg_s", self.search_avg_s, 0.3, 10.0)?;
        // BPSK: the squared signal's line at twice the offset stays within the 48 kS/s channel
        range("search_hz", self.search_hz, 100.0, if self.modulation() == Modulation::Bpsk { 10000.0 } else { 18000.0 })?;
        range("max_step_hz", self.max_step_hz, 0.001, 0.1)?;
        range("slew_hz_s", self.slew_hz_s, 0.01, 10.0)?;
        range("hysteresis_hz", self.hysteresis_hz, 0.0, 10.0)?;
        range("max_correction_hz", self.max_correction_hz, 10.0, 100000.0)?;
        range("min_snr_db", self.min_snr_db, 3.0, 40.0)?;
        range("lost_s", self.lost_s, 5.0, 3600.0)?;
        Ok(())
    }

    /// The beacon's nominal frequency, IF Hz, for an LNB LO.
    pub fn nominal_hz(&self, lnb_lo_hz: f64) -> f64 {
        match BEACONS.iter().find(|b| b.0 == self.beacon) {
            Some(b) => b.1 - lnb_lo_hz,
            None => self.freq_hz,
        }
    }

    pub fn modulation_name(&self) -> &str {
        match BEACONS.iter().find(|b| b.0 == self.beacon) {
            Some(b) => b.2,
            None => &self.modulation,
        }
    }

    pub fn modulation(&self) -> Modulation {
        match self.modulation_name() {
            "fsk" => Modulation::Fsk { shift_hz: self.fsk_shift_hz },
            "bpsk" => Modulation::Bpsk,
            _ => Modulation::Carrier,
        }
    }

    pub fn loop_cfg(&self) -> LoopCfg {
        LoopCfg {
            time_constant_s: self.time_constant_s,
            max_step_hz: self.max_step_hz,
            slew_hz_s: self.slew_hz_s,
            hysteresis_hz: self.hysteresis_hz,
            max_correction_hz: self.max_correction_hz,
            min_snr_db: self.min_snr_db,
            lost_s: self.lost_s,
            hold_s: (3.0 * self.avg_s).max(3.0),
            ..LoopCfg::default()
        }
    }

    /// The settings the estimator depends on (a change starts it anew).
    fn est_key(&self, lnb_lo_hz: f64) -> String {
        format!("{} {} {} {} {} {} {}", self.nominal_hz(lnb_lo_hz), self.modulation_name(), self.fsk_shift_hz, self.avg_s, self.track_hz, self.search_avg_s, self.search_hz)
    }
}

/// What the rest of the daemon reads.
pub struct Shared {
    /// The correction applied (f64 bits), Hz.
    applied: AtomicU64,
    pub cfg: Mutex<BeaconCfg>,
    /// The status object (`GET /api/beacon`), kept by the tracker.
    pub status: Mutex<Value>,
    /// The DATV receive slots running (the correction must ramp then).
    pub rx_running: [AtomicBool; 2],
    /// The narrowband core exists (else the beacon lock is unavailable).
    pub available: AtomicBool,
}

impl Shared {
    pub fn new(cfg: BeaconCfg) -> Shared {
        let s = Shared {
            applied: AtomicU64::new(0f64.to_bits()),
            cfg: Mutex::new(cfg),
            status: Mutex::new(Value::Null),
            rx_running: [AtomicBool::new(false), AtomicBool::new(false)],
            available: AtomicBool::new(false),
        };
        *s.status.lock().unwrap() = s.idle_status(None);
        s
    }

    /// The correction every receiver applies now, Hz.
    pub fn correction(&self) -> f64 {
        f64::from_bits(self.applied.load(Ordering::Relaxed))
    }

    pub fn set_correction(&self, c: f64) {
        self.applied.store(c.to_bits(), Ordering::Relaxed);
    }

    /// The correction a DATV slot follows (0 with `apply_datv` off).
    pub fn datv_target(&self) -> f64 {
        if self.cfg.lock().unwrap().apply_datv {
            self.correction()
        } else {
            0.0
        }
    }

    pub fn max_step_hz(&self) -> f64 {
        self.cfg.lock().unwrap().max_step_hz
    }

    pub fn rx_any_running(&self) -> bool {
        self.rx_running.iter().any(|r| r.load(Ordering::Relaxed))
    }

    /// The status while no tracker runs.
    pub fn idle_status(&self, error: Option<&str>) -> Value {
        let c = self.cfg.lock().unwrap().clone();
        json!({
            "enabled": c.enabled, "available": self.available.load(Ordering::Relaxed),
            "state": if !c.enabled { "off" } else if error.is_some() { "error" } else { "waiting" },
            "locked": false, "correction_hz": round(self.correction(), 3), "error": error,
            "beacon": c.beacon, "config": c,
        })
    }

    /// The status with the correction as it is now (the tracker writes the
    /// rest once a second).
    pub fn status_now(&self) -> Value {
        let mut v = self.status.lock().unwrap().clone();
        if v.is_object() {
            v["correction_hz"] = json!(round(self.correction(), 3));
        }
        v
    }

    /// The short form in `rx.status`, `nb.config`, `radio`.
    pub fn summary(&self) -> Value {
        let s = self.status.lock().unwrap();
        json!({
            "enabled": s["enabled"], "state": s["state"], "locked": s["locked"],
            "correction_hz": round(self.correction(), 3), "snr_db": s["snr_db"], "beacon": s["beacon"],
        })
    }
}

/// Estimator and loop of the beacon channel (in the narrowband thread).
pub struct Tracker {
    pub cfg: BeaconCfg,
    key: String,
    /// The beacon's nominal IF.
    pub nominal: f64,
    search: Analyzer,
    track: Analyzer,
    tracking: bool,
    pub lp: Loop,
    epoch: Instant,
    buf: Vec<[f32; 2]>,
    meas: Vec<Meas>,
    /// The beacon channel's actual centre (IF), when it is open.
    pub centre: Option<f64>,
    pub channel: Option<usize>,
    pub error: Option<String>,
    last: Option<Meas>,
    lnb_lo_hz: f64,
}

impl Tracker {
    pub fn new(cfg: BeaconCfg, lnb_lo_hz: f64, epoch: Instant) -> Tracker {
        let m = cfg.modulation();
        Tracker {
            key: cfg.est_key(lnb_lo_hz),
            nominal: cfg.nominal_hz(lnb_lo_hz),
            search: Analyzer::search(m, cfg.search_avg_s, cfg.search_hz),
            track: Analyzer::track(m, cfg.avg_s, cfg.track_hz),
            tracking: false,
            lp: Loop::new(cfg.loop_cfg()),
            epoch,
            buf: Vec::new(),
            meas: Vec::new(),
            centre: None,
            channel: None,
            error: None,
            last: None,
            lnb_lo_hz,
            cfg,
        }
    }

    /// New settings: the estimator starts anew if they concern it (the
    /// correction and the lock state stay otherwise).
    pub fn reconfigure(&mut self, cfg: BeaconCfg, lnb_lo_hz: f64) {
        if cfg.est_key(lnb_lo_hz) != self.key {
            let mut n = Tracker::new(cfg, lnb_lo_hz, self.epoch);
            n.lp.applied = self.lp.applied;
            n.centre = self.centre;
            n.channel = self.channel;
            *self = n;
        } else {
            self.lp.cfg = cfg.loop_cfg();
            self.cfg = cfg;
        }
    }

    /// Seconds since the epoch.
    pub fn t(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.epoch).as_secs_f64()
    }

    /// Where the beacon channel should be centred (IF): the nominal
    /// frequency plus the estimate rounded to 1 kHz once it is more than
    /// 8 kHz from `cur` (the channel holds +-20 kHz).
    pub fn wanted_centre(&self, now: Instant, cur: Option<f64>) -> f64 {
        let p = self.nominal + if self.lp.has_estimate() { self.lp.predict(self.t(now)) } else { self.lp.applied };
        match cur {
            Some(c) if (p - c).abs() <= 8000.0 => c,
            _ => self.nominal + ((p - self.nominal) / 1000.0).round() * 1000.0,
        }
    }

    /// The channel (re)opened at `centre`: the analysis starts anew.
    pub fn channel_moved(&mut self, ch: usize, centre: f64, now: Instant) {
        self.channel = Some(ch);
        self.centre = Some(centre);
        self.search.restart();
        self.track.restart();
        self.set_track_mix(now);
    }

    pub fn channel_closed(&mut self) {
        self.channel = None;
        self.centre = None;
    }

    fn set_track_mix(&mut self, now: Instant) {
        if let Some(c) = self.centre {
            let t = self.t(now) + self.track.window_s() / 2.0;
            self.track.set_mix(self.nominal + self.lp.predict(t) - c);
        }
    }

    /// Ring data was lost.
    pub fn gap(&mut self, n: u64) {
        self.search.skip(n);
        self.track.skip(n);
    }

    /// Samples of the beacon channel (interleaved int16 I, Q), read at
    /// `now`.
    pub fn feed(&mut self, iq: &[i16], now: Instant) {
        let Some(centre) = self.centre else { return };
        self.buf.clear();
        self.buf.extend(iq.chunks_exact(2).map(|c| [c[0] as f32, c[1] as f32]));
        self.meas.clear();
        let a = if self.tracking { &mut self.track } else { &mut self.search };
        a.feed(&self.buf, &mut self.meas);
        let pos = a.pos();
        let t_now = self.t(now);
        let ms = std::mem::take(&mut self.meas);
        for m in &ms {
            let t = t_now - (pos - m.mid) as f64 / est::FS;
            let z = centre + m.freq_hz - self.nominal;
            if m.coarse {
                self.lp.acquire(t, z, m.snr_db);
                if self.lp.state != LockState::Searching {
                    self.tracking = true;
                }
            } else {
                self.lp.measure(t, z, m.snr_db);
                if self.lp.state == LockState::Searching {
                    self.tracking = false;
                    self.search.restart();
                }
            }
            self.last = Some(m.clone());
        }
        self.meas = ms;
        if self.tracking && !self.meas.is_empty() {
            self.set_track_mix(now);
        }
    }

    /// The status object.
    pub fn status(&self, sh: &Shared, now: Instant) -> Value {
        let t = self.t(now);
        let lnb = self.lnb_lo_hz;
        let st = if self.error.is_some() && self.channel.is_none() {
            "error"
        } else if self.channel.is_none() {
            "waiting"
        } else {
            self.lp.state.name()
        };
        let lm = self.lp.last_meas;
        json!({
            "enabled": self.cfg.enabled,
            "available": sh.available.load(Ordering::Relaxed),
            "state": st,
            "locked": self.channel.is_some() && self.lp.state == LockState::Locked,
            "beacon": self.cfg.beacon,
            "modulation": self.cfg.modulation_name(),
            "beacon_hz": self.nominal,
            "beacon_downlink_hz": self.nominal + lnb,
            "channel": self.channel,
            "channel_centre_hz": self.centre,
            "correction_hz": round(sh.correction(), 3),
            "estimate_hz": self.lp.has_estimate().then(|| round(self.lp.predict(t), 3)),
            "drift_hz_s": self.lp.has_estimate().then(|| round(self.lp.drift(), 4)),
            "out_of_range": self.lp.out_of_range(t),
            "snr_db": self.last.as_ref().map(|m| round(m.snr_db, 1)),
            "measured_hz": lm.map(|m| round(m.1, 3)),
            "residual_hz": self.lp.last_residual.map(|r| round(r, 3)),
            "last_age_s": lm.map(|m| round((t - m.0).max(0.0), 1)),
            "measurements": self.lp.measurements,
            "misses": self.lp.misses,
            "acquisitions": self.lp.acquisitions,
            "losses": self.lp.losses,
            "bin_hz": round(if self.tracking { self.track.bin_hz() } else { self.search.bin_hz() } * if self.cfg.modulation() == Modulation::Bpsk { 0.5 } else { 1.0 }, 3),
            "error": self.error,
            "config": self.cfg,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nb::band::{Band, Generator};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn config_and_presets() {
        let c = BeaconCfg::default();
        c.validate().unwrap();
        assert_eq!(c.nominal_hz(9750e6), 739.75e6);
        assert_eq!(c.modulation(), Modulation::Bpsk);
        let l = BeaconCfg { beacon: "lower".into(), ..c.clone() };
        assert_eq!(l.nominal_hz(9750e6), 739.5e6);
        assert_eq!(l.modulation(), Modulation::Fsk { shift_hz: -400.0 });
        let u = BeaconCfg { beacon: "custom".into(), freq_hz: 739.6e6, modulation: "carrier".into(), ..c.clone() };
        assert_eq!(u.nominal_hz(9750e6), 739.6e6);
        assert_eq!(u.modulation(), Modulation::Carrier);
        assert!(BeaconCfg { beacon: "middle".into(), ..c.clone() }.validate().is_err());
        assert!(BeaconCfg { max_step_hz: 0.5, ..c.clone() }.validate().is_err());
        assert!(BeaconCfg { search_hz: 15000.0, ..c.clone() }.validate().is_err(), "BPSK: +-10 kHz");
        BeaconCfg { search_hz: 15000.0, beacon: "lower".into(), ..c }.validate().unwrap();
    }

    /// The whole lock faster than real time: the simulated band's beacon
    /// through the simulated LNB, a 48 kS/s channel at the beacon's
    /// nominal frequency, the tracker fed every 10 ms and ticked like the
    /// narrowband thread. Returns (time, LNB shift, correction) every
    /// second and the largest step.
    fn closed_loop(cfg: BeaconCfg, lnb: Arc<sim::SimLnb>, secs: f64, noise: f64) -> (Vec<(f64, f64, f64)>, f64) {
        closed_loop_with(cfg, lnb, secs, noise, false)
    }

    /// `idle`: nothing receives (the correction may jump).
    fn closed_loop_with(cfg: BeaconCfg, lnb: Arc<sim::SimLnb>, secs: f64, noise: f64, idle: bool) -> (Vec<(f64, f64, f64)>, f64) {
        let lnb_lo = 9750e6;
        let mut band = Band::qo100(lnb_lo);
        band.noise_dbfs_hz = noise;
        let epoch = Instant::now();
        let mut tr = Tracker::new(cfg, lnb_lo, epoch);
        let centre = tr.nominal;
        let mut g = Generator::with_clock(&band, centre, est::FS, 0.0, 1.0e9).with_lnb(lnb.clone(), 0.0);
        tr.channel_moved(0, centre, epoch);
        let (mut out, mut step) = (Vec::new(), 0.0f64);
        let mut v = Vec::new();
        let n = (secs * 100.0) as usize;
        for k in 1..=n {
            let now = epoch + Duration::from_micros(k as u64 * 10_000);
            v.clear();
            g.generate(480, &mut v);
            tr.feed(&v, now);
            let before = tr.lp.applied;
            let t = tr.t(now);
            let a = tr.lp.tick(t, None, idle);
            step = step.max((a - before).abs());
            if k % 100 == 0 {
                out.push((t, lnb.shift_at(t), a));
            }
        }
        (out, step)
    }

    fn worst_after(v: &[(f64, f64, f64)], t0: f64) -> f64 {
        v.iter().filter(|x| x.0 >= t0).map(|x| (x.2 - x.1).abs()).fold(0.0, f64::max)
    }

    #[test]
    fn closed_loop_follows_the_lnb_drift_for_every_beacon() {
        // 60 Hz off, drifting 1.5 Hz/s, plus a smooth random walk (0.05 Hz
        // RMS per sqrt(s)): the correction follows the drift and catches up
        // with the offset at 0.5 Hz/s, then stays within 0.7 Hz for the rest
        // of ten minutes (measured: worst 0.54..0.56, RMS 0.18..0.19 Hz;
        // without the walk worst 0.01..0.03 Hz)
        for beacon in ["centre", "lower", "upper"] {
            let lnb = Arc::new(sim::SimLnb::new(60.0, 1.5, 0.05, 9));
            let cfg = BeaconCfg { enabled: true, beacon: beacon.into(), ..BeaconCfg::default() };
            let (v, step) = closed_loop(cfg, lnb, 600.0, -128.0);
            let w = worst_after(&v, 360.0);
            assert!(w < 0.7, "{beacon}: worst error {w:.3} Hz after 360 s");
            assert!(step <= 0.03, "{beacon}: step {step}");
            let at = v.iter().find(|x| (x.2 - x.1).abs() < 1.0).map(|x| x.0).unwrap();
            assert!(at < 300.0, "{beacon}: caught up at {at:.0} s");
        }
        // a rough walk (0.3 Hz per sqrt(s)) wants a shorter time constant:
        // 5 s keeps it within about 1.2 Hz (20 s: 2.4 Hz)
        let lnb = Arc::new(sim::SimLnb::new(60.0, 1.5, 0.3, 9));
        let cfg = BeaconCfg { enabled: true, time_constant_s: 5.0, ..BeaconCfg::default() };
        let (v, _) = closed_loop(cfg, lnb, 600.0, -128.0);
        let w = worst_after(&v, 360.0);
        assert!(w < 1.6, "rough walk: worst error {w:.3} Hz");
    }

    #[test]
    #[ignore]
    fn closed_loop_survey() {
        for (walk, tau) in [(0.0, 20.0), (0.05, 20.0), (0.1, 20.0), (0.3, 20.0), (0.3, 5.0), (0.1, 10.0)] {
            for beacon in ["centre", "lower", "upper"] {
                let lnb = Arc::new(sim::SimLnb::new(60.0, 1.5, walk, 9));
                let cfg = BeaconCfg { enabled: true, beacon: beacon.into(), time_constant_s: tau, ..BeaconCfg::default() };
                let (v, _) = closed_loop(cfg, lnb, 600.0, -128.0);
                let w = worst_after(&v, 360.0);
                let rms = (v.iter().filter(|x| x.0 >= 360.0).map(|x| (x.2 - x.1).powi(2)).sum::<f64>() / v.iter().filter(|x| x.0 >= 360.0).count() as f64).sqrt();
                eprintln!("walk {walk} tau {tau} {beacon}: worst {w:.3} rms {rms:.3}");
            }
        }
    }

    #[test]
    fn closed_loop_with_a_large_offset_and_a_weak_beacon() {
        // -4.3 kHz (the search finds it), drifting back at 0.5 Hz/s; the
        // noise 6 dB higher than in the simulated band; nothing receives,
        // so the lock takes the correction at once, then follows
        let lnb = Arc::new(sim::SimLnb::new(-4300.0, 0.5, 0.0, 1));
        let cfg = BeaconCfg { enabled: true, ..BeaconCfg::default() };
        let (v, _) = closed_loop_with(cfg, lnb, 300.0, -122.0, true);
        let at = v.iter().find(|x| (x.2 - x.1).abs() < 5.0).map(|x| x.0).unwrap();
        assert!(at < 15.0, "locked at {at:.0} s");
        let w = worst_after(&v, 120.0);
        assert!(w < 1.0, "worst error {w:.3} Hz after 120 s");
    }
}
