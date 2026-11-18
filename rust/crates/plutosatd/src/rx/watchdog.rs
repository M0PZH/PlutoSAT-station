//! The false-lock watchdog of a fixed-MODCOD slot.
//!
//! With nearly identical consecutive PLFRAMEs (a TS of null packets) the
//! RX core (1.3) often acquires wrongly after a restart: the frame sync
//! reports LOCKED within a few frames, every frame fails (LDPC / BCH) and
//! the PLS decoder decodes no header, for seconds (on the board 1-20 s,
//! once more than 30 s, at 1 MS/s); the next restart has the usual chance
//! of acquiring right. The watchdog restarts the core when the frame sync
//! has been locked for [`Watchdog::timeout_s`] with at least half that
//! many failed frames (the core puts out the frames it finds) and
//!
//! * no frame that decodes (BCH ok), and
//! * with the PLS decoder (core >= 1.2) no confident decode of the loaded
//!   code (MODCOD and pilots) (`slot.rs` `pls_header`).
//!
//! A header decode only defers the restart, up to [`HEADER_DEFER`]
//! timeouts without a decoded frame: a false acquisition on nearly
//! identical frames reads the same wrong symbols in every frame and may
//! decode them consistently, as some code (on the board: 8psk3/5,
//! reserved31, qpsk9/10 without pilots with qpsk9/10 pilots loaded, and
//! qpsk5/6 pilots for 9.6 s); a decode of the loaded code itself is just
//! less likely. Decodes of other codes count for nothing: a transmitter on
//! another code rate (frames failing, the headers of its code decoding)
//! gets restarts (with the backoff below) that do not help, but cost
//! nothing either. A correctly locked signal that fades keeps its headers
//! decoding far below the threshold of its frames (the PLS code is decoded
//! at much lower Es/N0 than any QPSK code rate), so a fade restarts the
//! core only after `HEADER_DEFER` timeouts; one that takes the headers too
//! and leaves the frame sync flywheeling for a timeout costs one
//! re-acquisition when the signal comes back. Right acquisitions on the
//! board decoded their first frame at most 1.7 s after their first header
//! (1 MS/s: about 3 timeouts). Without the PLS decoder only decoded frames count
//! and the timeout is twice as long.
//!
//! The timeout is `max(frames x T_frame, min_s)` (12 frames, at least
//! 0.5 s: 0.5 s at 1 MS/s, 1.2 s at 333 kS/s, 12 s at 33 kS/s). On the
//! board (1 MS/s, null packets) most right acquisitions decode their first
//! header within 0.1-0.4 s of the start, a slow tail up to about 0.9 s
//! (with the frame sync locked from about 0.2 s and its frames failing); a
//! false one decodes none, for seconds. A slow right acquisition that the
//! watchdog restarts costs one more acquisition, a false one that it waits
//! for costs its timeout, hence the short timeout. It
//! runs from the first status reading with the frame sync locked; after
//! the frame sync has been out of lock for a timeout it starts again. A
//! run of restarts without a decoded frame in between (no signal the core
//! can decode, e.g. the frame sync locking on noise or on another code
//! rate) doubles the timeout from the 6th restart on, up to 8 x.
//!
//! The MODCOD scan does not use it: it has its own restarts of a hint and
//! of the found code (`scan.rs`).
//!
//! Pure logic on a caller-supplied clock, like the scan.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WatchdogCfg {
    /// Restart the core on a suspected false lock (fixed MODCOD).
    pub enabled: bool,
    /// Frames of frame sync lock without a decoded frame or header.
    pub frames: f64,
    /// The timeout is at least this long (s).
    pub min_s: f64,
}

impl Default for WatchdogCfg {
    fn default() -> Self {
        WatchdogCfg { enabled: true, frames: 12.0, min_s: 0.5 }
    }
}

impl WatchdogCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !(self.frames >= 2.0 && self.frames <= 1000.0) {
            return Err("watchdog.frames must be 2..1000".into());
        }
        if !(self.min_s >= 0.0 && self.min_s <= 600.0) {
            return Err("watchdog.min_s must be 0..600".into());
        }
        Ok(())
    }
}

/// What the receiver saw since the previous [`Watchdog::update`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WdObs {
    /// Frame sync state is LOCKED now.
    pub fs_locked: bool,
    /// Frames that decoded (BCH ok).
    pub ok_frames: u32,
    /// Frames that failed (BCH / LDPC).
    pub failed_frames: u32,
    /// A confident PLS decode of the loaded code (MODCOD and pilots).
    pub header: bool,
}

/// Timeouts that header decodes can defer a restart without a decoded frame.
pub const HEADER_DEFER: f64 = 6.0;

/// Restarts in a row without evidence before the timeout doubles.
pub const BACKOFF_AFTER: u32 = 5;
/// The largest factor of the backoff.
pub const BACKOFF_MAX: f64 = 8.0;

#[derive(Debug, Clone)]
pub struct Watchdog {
    cfg: WatchdogCfg,
    frame_s: f64,
    pls: bool,
    /// Start of the suspect interval: frame sync locked, no evidence.
    since: Option<f64>,
    /// Failed frames in the suspect interval.
    failed: u32,
    /// Since the frame sync locked without a decoded frame (header
    /// decodes do not end it), and its failed frames.
    nodec: Option<f64>,
    nodec_failed: u32,
    /// The frame sync is out of lock since.
    unlocked: Option<f64>,
    /// Restarts since the last decoded frame.
    streak: u32,
    /// Restarts so far.
    pub fires: u64,
}

impl Watchdog {
    /// `frame_s`: the PLFRAME duration of the loaded code; `pls`: the core
    /// has the PLS decoder.
    pub fn new(cfg: WatchdogCfg, frame_s: f64, pls: bool) -> Watchdog {
        Watchdog { cfg, frame_s, pls, since: None, failed: 0, nodec: None, nodec_failed: 0, unlocked: None, streak: 0, fires: 0 }
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    /// The timeout without the backoff.
    pub fn base_s(&self) -> f64 {
        (self.cfg.frames * self.frame_s).max(self.cfg.min_s) * if self.pls { 1.0 } else { 2.0 }
    }

    /// The timeout of the next restart (with the backoff).
    pub fn timeout_s(&self) -> f64 {
        let k = self.streak.saturating_sub(BACKOFF_AFTER - 1).min(3);
        self.base_s() * (1u32 << k) as f64
    }

    /// Failed frames the suspect interval needs.
    pub fn min_failed(&self) -> u32 {
        (self.cfg.frames / 2.0 * if self.pls { 1.0 } else { 2.0 }).ceil() as u32
    }

    /// Restarts since the last decoded frame.
    pub fn streak(&self) -> u32 {
        self.streak
    }

    /// The suspect interval so far at `t` (None: not in one).
    pub fn suspect_s(&self, t: f64) -> Option<f64> {
        self.since.map(|s| t - s)
    }

    /// Feed an observation at time `t`; true: restart the core now (then
    /// call [`Watchdog::restarted`]).
    pub fn update(&mut self, t: f64, o: WdObs) -> bool {
        if o.ok_frames > 0 {
            self.restarted();
            self.streak = 0;
            return false;
        }
        if !self.cfg.enabled {
            return false;
        }
        if !o.fs_locked {
            let u = *self.unlocked.get_or_insert(t);
            if t - u >= self.base_s() {
                // the signal went away: new intervals when it comes back
                self.restarted();
                self.unlocked = Some(u);
            }
            return false;
        }
        self.unlocked = None;
        let nodec = *self.nodec.get_or_insert(t);
        self.nodec_failed += o.failed_frames;
        let timeout = self.timeout_s();
        let mut fire = t - nodec >= HEADER_DEFER * timeout && self.nodec_failed >= self.min_failed();
        if self.pls && o.header {
            self.since = None;
            self.failed = 0;
        } else {
            let since = *self.since.get_or_insert(t);
            self.failed += o.failed_frames;
            fire |= t - since >= timeout && self.failed >= self.min_failed();
        }
        if fire {
            self.fires += 1;
            self.streak += 1;
        }
        fire
    }

    /// The core was restarted (by the watchdog or reloaded): new
    /// intervals; the backoff stays.
    pub fn restarted(&mut self) {
        self.since = None;
        self.failed = 0;
        self.nodec = None;
        self.nodec_failed = 0;
        self.unlocked = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rx::scan::frame_s;
    use plutosat_dsp::modcod::Modcod;

    /// The board's false acquisitions as a channel: after each restart the
    /// frame sync locks after `acq` frames; a false acquisition fails every
    /// frame and decodes no header, a right one decodes its first header
    /// `hdr` frames later and its first frame `ok` frames later.
    struct Chan {
        tf: f64,
        acq: f64,
        hdr: f64,
        ok: f64,
        loaded: f64,
        bad: bool,
    }

    impl Chan {
        fn obs(&self, t: f64, dt: f64) -> WdObs {
            let el = t - self.loaded;
            let fs = el >= self.acq * self.tf;
            let frames = if fs { (dt / self.tf).round().max(1.0) as u32 } else { 0 };
            if self.bad || el < (self.acq + self.ok) * self.tf {
                let header = !self.bad && el >= (self.acq + self.hdr) * self.tf;
                WdObs { fs_locked: fs, failed_frames: frames, header, ..Default::default() }
            } else {
                WdObs { fs_locked: true, ok_frames: frames, ..Default::default() }
            }
        }
    }

    /// Time to the first decoded frame with `bad` false acquisitions first.
    fn time_to_lock(sym_rate: f64, pilots: bool, bad: u32, hdr: f64, ok: f64) -> (f64, Watchdog) {
        let tf = frame_s(Modcod::DEFAULT, pilots, sym_rate);
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        let mut c = Chan { tf, acq: 2.5, hdr, ok, loaded: 0.0, bad: bad > 0 };
        let mut left = bad;
        let dt = 0.2; // the slot's status period
        let mut t = 0.0;
        while t < 600.0 {
            t += dt;
            let o = c.obs(t, dt);
            if o.ok_frames > 0 {
                w.update(t, o);
                return (t, w);
            }
            if w.update(t, o) {
                w.restarted();
                c.loaded = t;
                left = left.saturating_sub(1);
                c.bad = left > 0;
            }
        }
        (f64::INFINITY, w)
    }

    #[test]
    fn timeout_follows_the_frame_time() {
        let w = |sr: f64, p: bool| Watchdog::new(WatchdogCfg::default(), frame_s(Modcod::DEFAULT, p, sr), true);
        assert_eq!(w(1e6, true).timeout_s(), 0.5, "12 x 33.3 ms < 0.5 s");
        assert!((w(333_333.3, true).timeout_s() - 12.0 * 33282.0 / 333_333.3).abs() < 1e-9);
        assert!((w(33_333.3, false).timeout_s() - 12.0 * 32490.0 / 33_333.3).abs() < 1e-9);
        assert_eq!(w(2e6, false).timeout_s(), 0.5);
        // without the PLS decoder: twice as long, twice the failed frames
        let n = Watchdog::new(WatchdogCfg::default(), frame_s(Modcod::DEFAULT, true, 333_333.3), false);
        assert!((n.timeout_s() - 2.0 * w(333_333.3, true).timeout_s()).abs() < 1e-9);
        assert_eq!((w(1e6, true).min_failed(), n.min_failed()), (6, 12));
        assert!(WatchdogCfg { frames: 1.0, ..Default::default() }.validate().is_err());
        assert!(WatchdogCfg { min_s: -1.0, ..Default::default() }.validate().is_err());
        assert!(WatchdogCfg::default().validate().is_ok());
    }

    #[test]
    fn restarts_false_acquisitions() {
        for (sr, pilots) in [(1e6, true), (1e6, false), (333_333.3, true), (33_333.3, true)] {
            let tf = frame_s(Modcod::DEFAULT, pilots, sr);
            let (good, w) = time_to_lock(sr, pilots, 0, 3.0, 5.0);
            assert_eq!(w.fires, 0, "{sr} {pilots}");
            for bad in 1..=6 {
                let (t, w) = time_to_lock(sr, pilots, bad, 3.0, 5.0);
                assert_eq!(w.fires, bad as u64, "{sr} {pilots}: {bad} false acquisitions");
                // each costs the timeout after the frame sync's lock, plus the
                // status period; the 6th the double timeout
                let per = 2.5 * tf + w.base_s() + 0.2 + 1e-9;
                let k = bad as f64 + if bad >= 6 { 1.0 } else { 0.0 };
                assert!(t <= good + k * per + 0.2, "{sr} {pilots} {bad}: {t} vs {good} + {k} x {per}");
                assert_eq!(w.streak(), 0, "evidence ends the streak");
            }
        }
    }

    #[test]
    fn slow_right_acquisitions_are_left_alone() {
        // a right acquisition whose first header comes 8 frames after the
        // frame sync's lock and whose frames fail for 30 more (loops settling
        // at low Es/N0): the headers are the evidence
        for (sr, pilots) in [(1e6, true), (1e6, false), (333_333.3, false), (33_333.3, true)] {
            let (t, w) = time_to_lock(sr, pilots, 0, 8.0, 38.0);
            assert_eq!(w.fires, 0, "{sr} {pilots}");
            assert!(t.is_finite());
        }
    }

    #[test]
    fn fades_of_a_locked_signal() {
        let tf = frame_s(Modcod::DEFAULT, true, 1e6);
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        let mut t = 0.0;
        let step = |w: &mut Watchdog, t: &mut f64, o: WdObs| {
            *t += 0.2;
            w.update(*t, o)
        };
        for _ in 0..10 {
            assert!(!step(&mut w, &mut t, WdObs { fs_locked: true, ok_frames: 6, ..Default::default() }));
        }
        // a fade: frames fail, the headers keep decoding (now and then):
        // a restart only after HEADER_DEFER timeouts without a decoded frame
        for every in [1, 2] {
            let t0 = t;
            let mut fired = None;
            for k in 0..300 {
                let o = WdObs { fs_locked: true, failed_frames: 6, header: k % every == 0, ..Default::default() };
                if step(&mut w, &mut t, o) {
                    fired = Some(t - t0);
                    break;
                }
            }
            let f = fired.expect("no restart");
            assert!(f >= HEADER_DEFER * w.base_s() && f <= HEADER_DEFER * w.base_s() + 0.41, "{f}");
            w.restarted();
            step(&mut w, &mut t, WdObs { fs_locked: true, ok_frames: 6, ..Default::default() });
        }
        // the frame sync loses lock (signal gone): never, however long
        for _ in 0..300 {
            assert!(!step(&mut w, &mut t, WdObs::default()));
        }
        // the signal comes back as a false acquisition: after the timeout
        // from the frame sync's lock, not at once
        let t0 = t;
        let mut fired = None;
        for _ in 0..20 {
            if step(&mut w, &mut t, WdObs { fs_locked: true, failed_frames: 6, ..Default::default() }) {
                fired = Some(t - t0);
                break;
            }
        }
        let f = fired.expect("no restart");
        assert!(f >= w.base_s() && f <= w.base_s() + 0.41, "{f}");
        // a deep fade that leaves the frame sync flywheeling and takes the
        // headers too: one restart per timeout (no evidence: the backoff)
        w.restarted();
        let mut times = vec![];
        let t1 = t;
        while t - t1 < 30.0 {
            if step(&mut w, &mut t, WdObs { fs_locked: true, failed_frames: 6, ..Default::default() }) {
                w.restarted();
                times.push(t - t1);
            }
        }
        // timeouts 5 x 0.6, 1.0, 2.0, 4.0, 4.0, ... (the 0.2 s steps)
        assert!(times.len() >= 7 && times.len() <= 12, "{times:?}");
        let gaps: Vec<f64> = times.windows(2).map(|x| x[1] - x[0]).collect();
        assert!(gaps.last().unwrap() >= &(BACKOFF_MAX * w.base_s() - 1e-9), "{gaps:?}");
        // decodes again: the streak and the backoff end
        step(&mut w, &mut t, WdObs { fs_locked: true, ok_frames: 3, ..Default::default() });
        assert_eq!((w.streak(), w.timeout_s()), (0, w.base_s()));
    }

    #[test]
    fn needs_failed_frames_and_the_lock() {
        let tf = frame_s(Modcod::DEFAULT, true, 333_333.3);
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        // locked but no frames come out: not a false acquisition of the kind
        for k in 1..100 {
            assert!(!w.update(k as f64 * 0.2, WdObs { fs_locked: true, ..Default::default() }));
        }
        // frames that fail: now (the interval runs from the first lock)
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        let mut fired = None;
        for k in 1..100 {
            if w.update(k as f64 * 0.2, WdObs { fs_locked: true, failed_frames: 2, ..Default::default() }) {
                fired = Some(k);
                break;
            }
        }
        assert_eq!(fired, Some(7), "1.2 s after the first lock at 0.2 s");
        // the lock comes and goes (shorter than a timeout): the interval goes on
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        let mut fired = None;
        for k in 1..100 {
            let o = WdObs { fs_locked: k % 3 != 0, failed_frames: 2, ..Default::default() };
            if w.update(k as f64 * 0.2, o) {
                fired = Some(k);
                break;
            }
        }
        assert_eq!(fired, Some(7));
        // a single header decode that is not evidence (the caller decides)
        // vs. one that is
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        for k in 1..7 {
            assert!(!w.update(k as f64 * 0.2, WdObs { fs_locked: true, failed_frames: 2, ..Default::default() }));
        }
        w.update(1.4, WdObs { fs_locked: true, failed_frames: 2, header: true, ..Default::default() });
        assert_eq!(w.suspect_s(1.4), None);
        // disabled: never
        let mut w = Watchdog::new(WatchdogCfg { enabled: false, ..Default::default() }, tf, true);
        for k in 1..100 {
            assert!(!w.update(k as f64 * 0.2, WdObs { fs_locked: true, failed_frames: 2, ..Default::default() }));
        }
    }

    #[test]
    fn a_false_lock_that_decodes_the_loaded_code() {
        // the board's false acquisitions decode their wrong symbols
        // consistently now and then; even as the loaded code they defer
        // the restart HEADER_DEFER timeouts at most
        let tf = frame_s(Modcod::DEFAULT, true, 333_333.3);
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, true);
        let mut fired = None;
        for k in 1..200 {
            let o = WdObs { fs_locked: true, failed_frames: 2, header: k % 4 == 0, ..Default::default() };
            if w.update(k as f64 * 0.2, o) {
                fired = Some(k as f64 * 0.2);
                break;
            }
        }
        let f = fired.expect("no restart");
        assert!((f - 0.2 - HEADER_DEFER * w.base_s()).abs() < 0.21, "{f}");
    }

    #[test]
    fn without_the_pls_decoder() {
        // only decoded frames count (a header flag is ignored), the timeout
        // is twice as long
        let tf = frame_s(Modcod::DEFAULT, true, 1e6);
        let mut w = Watchdog::new(WatchdogCfg::default(), tf, false);
        let mut fired = None;
        for k in 1..100 {
            if w.update(k as f64 * 0.2, WdObs { fs_locked: true, failed_frames: 6, header: true, ..Default::default() }) {
                fired = Some(k);
                break;
            }
        }
        assert_eq!(fired, Some(6), "1.0 s after the first lock");
    }
}
