//! MODCOD "auto": the software scan over the QPSK MODCOD x pilots
//! hypotheses (the PL frame sync must be told the PLHEADER to correlate).
//!
//! While not locked, each hypothesis gets
//! `clamp(dwell_frames * T_frame, min_dwell_s, max_dwell_s)` (`T_frame`
//! from `plframe_symbols(pilots) / sym_rate`), or less when frame sync is
//! locked but `fail_frames` frames in a row fail. (The PL frame sync locks
//! on any QPSK frame of the right symbol rate and Gold code, whatever
//! MODCOD and pilot setting it was told: its coherent frame-type decision
//! follows the received frames. Only decoding tells the hypotheses apart.) The first frame that decodes (BCH ok)
//! ends the scan. After a loss of lock the found MODCOD is kept for
//! `relock_s`, then the scan starts over with it first.
//!
//! Pure logic on a caller-supplied clock: the slot thread feeds it
//! observations, it answers with the hypothesis to load.

use plutosat_dsp::modcod::{plframe_symbols, Modcod};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ScanCfg {
    /// Frames per hypothesis (scaled by the frame duration).
    pub dwell_frames: f64,
    pub min_dwell_s: f64,
    pub max_dwell_s: f64,
    /// Consecutive failed frames (with frame sync locked) that end a hypothesis early.
    pub fail_frames: u32,
    /// After a loss of lock: keep the found MODCOD this long before scanning.
    pub relock_s: f64,
    /// Order of the MODCODs (all 11 if empty; missing ones are appended).
    pub order: Vec<String>,
}

/// Common QO-100 MODCODs first.
pub const DEFAULT_ORDER: [&str; 11] = [
    "qpsk2/3", "qpsk3/4", "qpsk1/2", "qpsk4/5", "qpsk5/6", "qpsk3/5", "qpsk8/9", "qpsk9/10", "qpsk2/5", "qpsk1/3", "qpsk1/4",
];

impl Default for ScanCfg {
    fn default() -> Self {
        ScanCfg {
            dwell_frames: 8.0,
            min_dwell_s: 0.3,
            max_dwell_s: 12.0,
            fail_frames: 4,
            relock_s: 5.0,
            order: DEFAULT_ORDER.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl ScanCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !(self.dwell_frames >= 1.0 && self.dwell_frames <= 1000.0) {
            return Err("scan.dwell_frames must be 1..1000".into());
        }
        if !(self.min_dwell_s >= 0.0 && self.max_dwell_s >= self.min_dwell_s && self.max_dwell_s <= 600.0) {
            return Err("scan: need 0 <= min_dwell_s <= max_dwell_s <= 600".into());
        }
        if !(self.relock_s >= 0.0 && self.relock_s <= 3600.0) {
            return Err("scan.relock_s must be 0..3600".into());
        }
        for m in &self.order {
            m.parse::<Modcod>().map_err(|e| format!("scan.order: {e}"))?;
        }
        Ok(())
    }

    /// The MODCODs in scan order.
    pub fn modcods(&self) -> Vec<Modcod> {
        let mut v: Vec<Modcod> = Vec::new();
        for m in self.order.iter().filter_map(|s| s.parse::<Modcod>().ok()) {
            if !v.contains(&m) {
                v.push(m);
            }
        }
        for m in Modcod::all() {
            if !v.contains(&m) {
                v.push(m);
            }
        }
        v
    }
}

/// A MODCOD + pilots hypothesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hyp {
    pub modcod: Modcod,
    pub pilots: bool,
}

/// Frame duration in seconds.
pub fn frame_s(pilots: bool, sym_rate: f64) -> f64 {
    plframe_symbols(pilots) as f64 / sym_rate
}

/// What the receiver saw since the previous [`Scanner::update`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Obs {
    /// Frame sync state is LOCKED.
    pub fs_locked: bool,
    /// Frames that decoded (BCH ok).
    pub ok_frames: u32,
    /// Frames that failed (BCH / LDPC).
    pub failed_frames: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// Trying hypothesis `idx` since `since`.
    Scanning { idx: usize, since: f64 },
    Locked,
    /// Lost at `since`; kept until `relock_s` has passed.
    Lost { since: f64 },
}

/// Status of the scan for the API.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScanStatus {
    pub index: usize,
    pub count: usize,
    pub pass: u32,
    pub modcod: String,
    pub pilots: bool,
    pub dwell_s: f64,
    pub elapsed_s: f64,
}

pub struct Scanner {
    cfg: ScanCfg,
    sym_rate: f64,
    list: Vec<Hyp>,
    pub phase: Phase,
    pub pass: u32,
    /// The hypothesis loaded in the core.
    pub current: Hyp,
    consec_fail: u32,
    last_ok: f64,
}

impl Scanner {
    /// A scan starting now (`t`): load [`Scanner::current`].
    pub fn new(cfg: ScanCfg, sym_rate: f64, t: f64) -> Scanner {
        let list: Vec<Hyp> =
            cfg.modcods().into_iter().flat_map(|m| [Hyp { modcod: m, pilots: false }, Hyp { modcod: m, pilots: true }]).collect();
        Scanner {
            cfg,
            sym_rate,
            current: list[0],
            list,
            phase: Phase::Scanning { idx: 0, since: t },
            pass: 1,
            consec_fail: 0,
            last_ok: t,
        }
    }

    pub fn dwell(&self, h: Hyp) -> f64 {
        (self.cfg.dwell_frames * frame_s(h.pilots, self.sym_rate)).clamp(self.cfg.min_dwell_s, self.cfg.max_dwell_s)
    }

    /// Time without decoded frames after which a lock counts as lost.
    fn loss_s(&self) -> f64 {
        (4.0 * frame_s(self.current.pilots, self.sym_rate)).max(1.0)
    }

    pub fn count(&self) -> usize {
        self.list.len()
    }

    fn goto(&mut self, idx: usize, t: f64) -> Option<Hyp> {
        let mut idx = idx;
        if idx >= self.list.len() {
            self.pass += 1;
            idx = 0;
        }
        self.phase = Phase::Scanning { idx, since: t };
        self.consec_fail = 0;
        let h = self.list[idx];
        let changed = h != self.current;
        self.current = h;
        changed.then_some(h)
    }

    /// Feed an observation at time `t`; returns a hypothesis to load into
    /// the core (restart it) when that changes.
    pub fn update(&mut self, t: f64, o: Obs) -> Option<Hyp> {
        if o.ok_frames > 0 {
            self.last_ok = t;
            self.consec_fail = 0;
            if self.phase != Phase::Locked {
                self.phase = Phase::Locked;
            }
            return None;
        }
        if o.fs_locked {
            self.consec_fail += o.failed_frames;
        } else {
            self.consec_fail = 0;
        }
        match self.phase {
            Phase::Scanning { idx, since } => {
                let dwell = self.dwell(self.current);
                let early = o.fs_locked && self.cfg.fail_frames > 0 && self.consec_fail >= self.cfg.fail_frames;
                if t - since >= dwell || early {
                    return self.goto(idx + 1, t);
                }
                None
            }
            Phase::Locked => {
                if !o.fs_locked && t - self.last_ok >= frame_s(self.current.pilots, self.sym_rate)
                    || t - self.last_ok >= self.loss_s()
                {
                    self.phase = Phase::Lost { since: t };
                }
                None
            }
            Phase::Lost { since } => {
                if t - since >= self.cfg.relock_s {
                    // start over with the found MODCOD first
                    let found = self.current;
                    if let Some(p) = self.list.iter().position(|h| *h == found) {
                        let h = self.list.remove(p);
                        self.list.insert(0, h);
                    }
                    self.pass = 1;
                    self.phase = Phase::Scanning { idx: 0, since: t };
                    self.consec_fail = 0;
                    self.current = self.list[0];
                }
                None
            }
        }
    }

    pub fn status(&self, t: f64) -> Option<ScanStatus> {
        match self.phase {
            Phase::Scanning { idx, since } => Some(ScanStatus {
                index: idx,
                count: self.list.len(),
                pass: self.pass,
                modcod: self.current.modcod.name().to_string(),
                pilots: self.current.pilots,
                dwell_s: self.dwell(self.current),
                elapsed_s: t - since,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> Modcod {
        s.parse().unwrap()
    }

    /// A simulated channel like the PL core: frame sync locks after `acq` s
    /// on every hypothesis, only the true one decodes.
    fn run(truth: Hyp, sym_rate: f64, cfg: ScanCfg, limit: f64) -> (f64, Scanner) {
        let mut t = 0.0;
        let dt = 0.05;
        let mut s = Scanner::new(cfg, sym_rate, t);
        let mut loaded_at = 0.0;
        let tf = frame_s(truth.pilots, sym_rate);
        let acq = 3.0 * tf;
        while t < limit {
            t += dt;
            let el = t - loaded_at;
            let o = if s.current == truth && el > acq {
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0 }
            } else if el > acq {
                Obs { fs_locked: true, ok_frames: 0, failed_frames: (dt / tf).ceil() as u32 }
            } else {
                Obs::default()
            };
            if s.update(t, o).is_some() {
                loaded_at = t;
            }
            if s.phase == Phase::Locked {
                return (t, s);
            }
        }
        (f64::INFINITY, s)
    }

    #[test]
    fn finds_every_hypothesis() {
        for mc in Modcod::all() {
            for pilots in [false, true] {
                let truth = Hyp { modcod: mc, pilots };
                let (t, s) = run(truth, 1e6, ScanCfg::default(), 60.0);
                assert!(t.is_finite(), "{mc} pilots {pilots} not found");
                assert_eq!(s.current, truth);
                assert!(t < 22.0 * 0.35 + 1.0, "{mc} {pilots}: {t}");
            }
        }
    }

    #[test]
    fn dwell_scales_with_frame_time() {
        let s = Scanner::new(ScanCfg::default(), 333e3, 0.0);
        let h = Hyp { modcod: m("qpsk1/2"), pilots: false };
        assert!((s.dwell(h) - 8.0 * 32490.0 / 333e3).abs() < 1e-9);
        let s = Scanner::new(ScanCfg::default(), 2e6, 0.0);
        assert_eq!(s.dwell(h), 0.3);
        // a slow rate: about 1 s per frame, capped at max_dwell_s
        let s = Scanner::new(ScanCfg::default(), 33e3, 0.0);
        assert!((s.dwell(h) - 8.0 * 32490.0 / 33e3).abs() < 1e-9);
        let s = Scanner::new(ScanCfg { dwell_frames: 20.0, ..Default::default() }, 33e3, 0.0);
        assert_eq!(s.dwell(h), 12.0);
    }

    #[test]
    fn early_reject_when_frame_sync_locks() {
        // frame sync locks, frames fail: each wrong hypothesis ends after
        // acquisition + fail_frames frames, much faster than the dwell
        let cfg = ScanCfg { dwell_frames: 30.0, ..Default::default() };
        let full_dwell = 30.0 * 33282.0 / 333e3;
        for pilots in [false, true] {
            let truth = Hyp { modcod: m("qpsk1/4"), pilots }; // last in the order
            let (t, s) = run(truth, 333e3, cfg.clone(), 300.0);
            assert_eq!(s.pass, 1);
            assert!(t < 22.0 * full_dwell / 3.0, "{t}");
        }
    }

    #[test]
    fn loss_and_rescan() {
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0);
        let truth = s.list[5];
        while s.current != truth {
            let t = match s.phase {
                Phase::Scanning { since, .. } => since + 1.0,
                _ => unreachable!(),
            };
            s.update(t, Obs::default());
        }
        let t0 = 100.0;
        s.update(t0, Obs { fs_locked: true, ok_frames: 3, failed_frames: 0 });
        assert_eq!(s.phase, Phase::Locked);
        assert!(s.status(t0).is_none());
        // frames stop decoding (frame sync still locked): lost after ~1 s,
        // rescan after relock_s more
        assert_eq!(s.update(t0 + 0.5, Obs { fs_locked: true, ..Default::default() }), None);
        assert_eq!(s.phase, Phase::Locked);
        s.update(t0 + 1.1, Obs { fs_locked: true, ..Default::default() });
        assert!(matches!(s.phase, Phase::Lost { .. }));
        // comes back within relock_s: locked again without a rescan
        s.update(t0 + 3.0, Obs { fs_locked: true, ok_frames: 1, failed_frames: 0 });
        assert_eq!(s.phase, Phase::Locked);
        s.update(t0 + 5.0, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        s.update(t0 + 9.0, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        s.update(t0 + 10.1, Obs::default());
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
        assert_eq!(s.current, truth, "rescan starts with the found MODCOD");
        assert_eq!(s.status(t0 + 10.1).unwrap().count, 22);
    }

    #[test]
    fn order() {
        let c = ScanCfg { order: vec!["qpsk9/10".into(), "1/4".into()], ..Default::default() };
        let v = c.modcods();
        assert_eq!(v.len(), 11);
        assert_eq!(v[0], m("qpsk9/10"));
        assert_eq!(v[1], m("qpsk1/4"));
        assert!(ScanCfg { order: vec!["x".into()], ..Default::default() }.validate().is_err());
    }
}
