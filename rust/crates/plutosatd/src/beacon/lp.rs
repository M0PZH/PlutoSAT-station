//! The beacon loop: from the estimator's measurements to the correction
//! every receiver applies.
//!
//! * **Filter.** A critically damped alpha-beta filter (the fading-memory
//!   polynomial filter of order 1) keeps the beacon's offset `x` and its
//!   drift `v`: with the discount θ = exp(-dt / τ) per measurement,
//!   α = 1 - θ², β = (1 - θ)². A constant drift is followed without lag; τ
//!   (`time_constant_s`) sets how much the measurement noise is smoothed.
//!   After an acquisition the gains start as the expanding-memory (least
//!   squares) filter's, α = 2 (2n + 1) / ((n + 1)(n + 2)), β = 6 / ((n + 1)
//!   (n + 2)) for the n-th measurement, until they fall below the fading
//!   ones: the drift is known after a few measurements, not after several
//!   time constants.
//! * **Gate.** A measurement more than `outlier_hz` (+ 2 Hz per second
//!   since the last good one) from the prediction, or below `min_snr_db`,
//!   is a miss. Locking: `lock_count` good measurements in a row after the
//!   search found the beacon (a miss sends it back to the search). Locked:
//!   misses for more than `hold_s` make it holding (the prediction goes on
//!   with the last drift, for at most `lost_s`); after `lost_s` without a
//!   good measurement it searches again, and the correction stays where it
//!   was.
//! * **Ramp.** The correction applied (`applied`) follows the prediction
//!   (clamped to +-`max_correction_hz`): every tick (the narrowband
//!   thread's 10 ms period) it moves by the estimated drift (so a station
//!   keeps its frequency while the LNB drifts) plus a catch-up towards the
//!   prediction of at most `slew_hz_s` (0.5 Hz/s), which starts once the
//!   difference exceeds `hysteresis_hz` and goes all the way; no step is
//!   larger than `max_step_hz`. What a receiver hears move is the catch-up
//!   only: 0.5 Hz/s is 6.3 Hz over an FT8 transmission, which the decoder
//!   takes (it fails beyond about 8 Hz). It moves while locked or holding,
//!   never while searching or locking. With nothing receiving (`may_jump`)
//!   it takes the prediction at once.

/// The loop's settings (from `[beacon]`).
#[derive(Debug, Clone, PartialEq)]
pub struct LoopCfg {
    pub time_constant_s: f64,
    pub max_step_hz: f64,
    pub slew_hz_s: f64,
    pub hysteresis_hz: f64,
    pub max_correction_hz: f64,
    pub min_snr_db: f64,
    pub outlier_hz: f64,
    pub lock_count: u32,
    pub hold_s: f64,
    pub lost_s: f64,
}

impl Default for LoopCfg {
    fn default() -> Self {
        LoopCfg {
            time_constant_s: 20.0,
            max_step_hz: 0.05,
            slew_hz_s: 0.5,
            hysteresis_hz: 0.25,
            max_correction_hz: 20000.0,
            min_snr_db: 10.0,
            outlier_hz: 20.0,
            lock_count: 3,
            hold_s: 3.0,
            lost_s: 60.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    Searching,
    Locking,
    Locked,
    Holding,
}

impl LockState {
    pub fn name(&self) -> &'static str {
        match self {
            LockState::Searching => "searching",
            LockState::Locking => "locking",
            LockState::Locked => "locked",
            LockState::Holding => "holding",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Loop {
    pub cfg: LoopCfg,
    pub state: LockState,
    /// Offset and drift at `t_x`.
    x: f64,
    v: f64,
    t_x: f64,
    /// A prediction exists (the beacon was found once).
    valid: bool,
    pub applied: f64,
    moving: bool,
    t_tick: f64,
    good: u32,
    /// Measurements taken since the acquisition (the expanding-memory start).
    since_acq: u32,
    last_ok: f64,
    /// Counters and the last measurement (status).
    pub measurements: u64,
    pub misses: u64,
    pub acquisitions: u64,
    pub losses: u64,
    pub last_meas: Option<(f64, f64, f64)>,
    pub last_residual: Option<f64>,
}

impl Loop {
    pub fn new(cfg: LoopCfg) -> Loop {
        Loop {
            cfg,
            state: LockState::Searching,
            x: 0.0,
            v: 0.0,
            t_x: 0.0,
            valid: false,
            applied: 0.0,
            moving: false,
            t_tick: 0.0,
            good: 0,
            since_acq: 0,
            last_ok: 0.0,
            measurements: 0,
            misses: 0,
            acquisitions: 0,
            losses: 0,
            last_meas: None,
            last_residual: None,
        }
    }

    /// The predicted offset at `t` (the last drift extrapolated for at most
    /// `lost_s`).
    pub fn predict(&self, t: f64) -> f64 {
        if !self.valid {
            return self.applied;
        }
        self.x + self.v * (t - self.t_x).clamp(0.0, self.cfg.lost_s)
    }

    pub fn drift(&self) -> f64 {
        self.v
    }

    pub fn has_estimate(&self) -> bool {
        self.valid
    }

    /// The search found the beacon at offset `z` at time `t`.
    pub fn acquire(&mut self, t: f64, z: f64, snr_db: f64) {
        self.last_meas = Some((t, z, snr_db));
        self.measurements += 1;
        if snr_db < self.cfg.min_snr_db {
            self.miss(t);
            return;
        }
        // a re-acquisition close to the prediction keeps the drift
        if !(self.valid && (z - self.predict(t)).abs() < self.cfg.outlier_hz) {
            self.v = 0.0;
            self.since_acq = 1;
        }
        self.x = z;
        self.t_x = t;
        self.valid = true;
        self.good = 1;
        self.last_ok = t;
        self.last_residual = None;
        self.state = if self.cfg.lock_count <= 1 { LockState::Locked } else { LockState::Locking };
        if self.state == LockState::Locked {
            self.acquisitions += 1;
        }
    }

    /// A tracking measurement: offset `z` at time `t`. Returns whether it
    /// was taken (else a miss).
    pub fn measure(&mut self, t: f64, z: f64, snr_db: f64) -> bool {
        self.last_meas = Some((t, z, snr_db));
        self.measurements += 1;
        if !self.valid || self.state == LockState::Searching {
            return false;
        }
        let p = self.predict(t);
        let r = z - p;
        let gate = self.cfg.outlier_hz + 2.0 * (t - self.last_ok).max(0.0);
        if snr_db < self.cfg.min_snr_db || r.abs() > gate {
            self.miss(t);
            return false;
        }
        self.last_residual = Some(r);
        let dt = (t - self.t_x).max(1e-3);
        let th = (-dt / self.cfg.time_constant_s.max(1e-3)).exp();
        let n = self.since_acq as f64;
        let (ae, be) = (2.0 * (2.0 * n + 1.0) / ((n + 1.0) * (n + 2.0)), 6.0 / ((n + 1.0) * (n + 2.0)));
        let (a, b) = ((1.0 - th * th).max(ae), ((1.0 - th) * (1.0 - th)).max(be));
        self.since_acq += 1;
        let vp = self.v;
        self.x = p + a * r;
        self.v = vp + b / dt * r;
        self.t_x = t;
        self.last_ok = t;
        self.good += 1;
        match self.state {
            LockState::Locking if self.good >= self.cfg.lock_count => {
                self.state = LockState::Locked;
                self.acquisitions += 1;
            }
            LockState::Holding => self.state = LockState::Locked,
            _ => {}
        }
        true
    }

    /// No usable measurement at `t`.
    pub fn miss(&mut self, t: f64) {
        self.misses += 1;
        self.good = 0;
        match self.state {
            LockState::Locking => self.state = LockState::Searching,
            LockState::Locked if t - self.last_ok > self.cfg.hold_s => self.state = LockState::Holding,
            LockState::Holding if t - self.last_ok > self.cfg.lost_s => {
                self.state = LockState::Searching;
                self.losses += 1;
                // the correction stays; the prediction stops moving
                self.x = self.predict(t);
                self.v = 0.0;
                self.t_x = t;
            }
            _ => {}
        }
    }

    /// The target the correction moves to.
    pub fn target(&self, t: f64) -> f64 {
        let m = self.cfg.max_correction_hz;
        self.predict(t).clamp(-m, m)
    }

    /// The prediction is beyond `max_correction_hz`.
    pub fn out_of_range(&self, t: f64) -> bool {
        self.valid && self.predict(t).abs() > self.cfg.max_correction_hz
    }

    /// One ramp step at `t` towards `want` (None: the lock's prediction,
    /// if locked or holding; else the correction stays). `may_jump`: nothing
    /// receives, the correction may change at once. Returns the correction.
    pub fn tick(&mut self, t: f64, want: Option<f64>, may_jump: bool) -> f64 {
        let dt = (t - self.t_tick).clamp(0.0, 0.1);
        self.t_tick = t;
        let (target, ff) = match want {
            Some(w) => (w, 0.0),
            None if matches!(self.state, LockState::Locked | LockState::Holding) => {
                let tg = self.target(t);
                // the drift, while the prediction is within the clamp
                (tg, if tg == self.predict(t) { self.v * dt } else { 0.0 })
            }
            None => return self.applied,
        };
        if may_jump {
            self.applied = target;
            self.moving = false;
            return self.applied;
        }
        let d = target - (self.applied + ff);
        if !self.moving && d.abs() > self.cfg.hysteresis_hz {
            self.moving = true;
        }
        let mut step = ff;
        if self.moving {
            let c = self.cfg.slew_hz_s * dt;
            if d.abs() <= c {
                step += d;
                self.moving = false;
            } else {
                step += c * d.signum();
            }
        }
        let m = self.cfg.max_step_hz;
        self.applied += step.clamp(-m, m);
        self.applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LoopCfg {
        LoopCfg::default()
    }

    /// Run the loop for `secs` against an offset `f(t)`, measurements every
    /// second with Gaussian noise `sigma`, ticks every 10 ms; returns the
    /// worst |applied - f| after `settle` s and the largest step.
    fn run(l: &mut Loop, f: impl Fn(f64) -> f64, secs: f64, sigma: f64, settle: f64, t0: f64) -> (f64, f64) {
        let mut rng = 12345u64;
        let mut gauss = || {
            let mut s = 0.0;
            for _ in 0..12 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                s += (rng >> 11) as f64 / (1u64 << 53) as f64;
            }
            s - 6.0
        };
        let (mut worst, mut step) = (0.0f64, 0.0f64);
        let n = (secs * 100.0) as usize;
        for k in 1..=n {
            let t = t0 + k as f64 * 0.01;
            if k % 100 == 0 {
                // the measurement of the second that ended: at its middle
                let tm = t - 0.5;
                if l.state == LockState::Searching {
                    l.acquire(tm, f(tm) + sigma * gauss(), 30.0);
                } else {
                    l.measure(tm, f(tm) + sigma * gauss(), 30.0);
                }
            }
            let before = l.applied;
            let a = l.tick(t, None, false);
            step = step.max((a - before).abs());
            if t - t0 > settle {
                worst = worst.max((a - f(t)).abs());
            }
        }
        (worst, step)
    }

    #[test]
    fn locks_and_follows_a_constant_drift_without_lag() {
        let mut l = Loop::new(cfg());
        l.applied = 0.0;
        // starts at 3 Hz, drifts 1 Hz/s: the catch-up (0.5 Hz/s on top of
        // the drift) closes the gap, then the filter follows the drift
        let (worst, step) = run(&mut l, |t| 3.0 + 1.0 * t, 600.0, 0.2, 120.0, 0.0);
        assert_eq!(l.state, LockState::Locked);
        assert!(worst < 0.6, "worst error {worst:.3} Hz");
        assert!(step <= 0.05 + 1e-12, "step {step}");
        assert!((l.drift() - 1.0).abs() < 0.05, "drift {}", l.drift());
    }

    #[test]
    fn time_constant_smooths_the_noise() {
        // a fixed offset, 1 Hz RMS measurement noise: after settling the
        // correction wanders by less than about a quarter of it
        let mut l = Loop::new(LoopCfg { time_constant_s: 30.0, ..cfg() });
        let (worst, _) = run(&mut l, |_| 100.0, 1200.0, 1.0, 400.0, 0.0);
        assert!(worst < 0.8, "worst {worst:.3}");
        let mut fast = Loop::new(LoopCfg { time_constant_s: 3.0, ..cfg() });
        let (wf, _) = run(&mut fast, |_| 100.0, 1200.0, 1.0, 400.0, 0.0);
        assert!(wf > worst, "a shorter time constant passes more noise: {wf:.3} vs {worst:.3}");
    }

    #[test]
    fn rate_limit_and_hysteresis() {
        let mut l = Loop::new(cfg());
        l.acquire(0.0, 1000.0, 30.0);
        for k in 1..=3 {
            l.measure(k as f64, 1000.0, 30.0);
        }
        assert_eq!(l.state, LockState::Locked);
        // 1 kHz at the catch-up rate, 0.5 Hz/s: 0.5 Hz in a second
        let mut t = 3.0;
        let a0 = l.tick(t, None, false);
        for _ in 0..100 {
            t += 0.01;
            l.tick(t, None, false);
        }
        assert!((l.applied - a0 - 0.5).abs() < 1e-6, "{}", l.applied);
        // with nothing receiving it jumps
        l.tick(t + 0.01, None, true);
        assert_eq!(l.applied, 1000.0);
        // hysteresis: a 0.2 Hz change does not move it, 0.3 Hz does
        for k in 4..=40 {
            l.measure(k as f64, 1000.2, 30.0);
        }
        let a = l.tick(40.0, None, false);
        assert!((a - 1000.0).abs() < 0.01, "inside the hysteresis: only the (tiny) drift moves it: {a}");
        for k in 41..=200 {
            l.measure(k as f64, 1000.3, 30.0);
        }
        let mut a = 0.0;
        for k in 0..200 {
            a = l.tick(200.0 + k as f64 * 0.01, None, false);
        }
        assert!((a - 1000.3).abs() < 0.01, "{a}");
        // the step limit caps drift + catch-up
        let mut q = Loop::new(LoopCfg { max_step_hz: 0.001, ..cfg() });
        q.acquire(0.0, 100.0, 30.0);
        q.measure(1.0, 100.0, 30.0);
        q.measure(2.0, 100.0, 30.0);
        let a0 = q.tick(2.0, None, false);
        assert!((q.tick(2.01, None, false) - a0 - 0.001).abs() < 1e-12);
    }

    #[test]
    fn loss_hold_and_reacquire() {
        let mut l = Loop::new(LoopCfg { lost_s: 20.0, ..cfg() });
        let f = |t: f64| 5.0 + 0.5 * t;
        let mut t = 0.0;
        l.acquire(t, f(t), 30.0);
        while t < 100.0 {
            t += 1.0;
            l.measure(t, f(t), 30.0);
            for k in 0..100 {
                l.tick(t + k as f64 * 0.01, None, false);
            }
        }
        assert_eq!(l.state, LockState::Locked);
        // the beacon goes: holding with the drift extrapolated
        for _ in 0..10 {
            t += 1.0;
            l.measure(t, 0.0, 2.0);
            for k in 0..100 {
                l.tick(t + k as f64 * 0.01, None, false);
            }
        }
        assert_eq!(l.state, LockState::Holding);
        assert!((l.applied - f(t)).abs() < 0.6, "extrapolated: {} vs {}", l.applied, f(t));
        // gone for longer than lost_s: searching, the correction stays
        for _ in 0..15 {
            t += 1.0;
            l.miss(t);
        }
        assert_eq!(l.state, LockState::Searching);
        assert_eq!(l.losses, 1);
        let held = l.applied;
        l.tick(t + 0.01, None, false);
        assert_eq!(l.applied, held, "no movement while searching");
        // a wild measurement does not lock; the search finds it again
        assert!(!l.measure(t + 1.0, 5000.0, 30.0));
        t += 2.0;
        l.acquire(t, f(t), 30.0);
        assert_eq!(l.state, LockState::Locking);
        for _ in 0..3 {
            t += 1.0;
            l.measure(t, f(t), 30.0);
        }
        assert_eq!(l.state, LockState::Locked);
        assert_eq!(l.acquisitions, 2);
        // an outlier while locked is a miss, not a step
        let before = l.predict(t + 1.0);
        assert!(!l.measure(t + 1.0, f(t + 1.0) + 400.0, 30.0));
        assert!((l.predict(t + 1.0) - before).abs() < 1e-9);
    }

    #[test]
    fn clamped_to_the_maximum_correction() {
        let mut l = Loop::new(LoopCfg { max_correction_hz: 500.0, lock_count: 1, ..cfg() });
        l.acquire(0.0, 800.0, 30.0);
        assert!(l.out_of_range(0.0));
        assert_eq!(l.tick(0.01, None, true), 500.0);
    }
}
