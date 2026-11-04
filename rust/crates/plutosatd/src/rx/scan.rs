//! MODCOD "auto": the software scan over the QPSK MODCOD x pilots
//! hypotheses (the PL frame sync must be told the PLHEADER to correlate).
//!
//! With the RX core's PLS decoder (VERSION >= 1.2, [`Scanner::new`] `pls`)
//! the hardware reads MODCOD, frame size and pilots from the PLHEADERs. Its
//! result is a hint, not the answer (on the board it still misreads some
//! codes): `pls_count` equal confident decodes ([`Obs::pls`]) of a code
//! this receiver decodes make the scan try that code at once; it counts
//! only when frames decode, as any hypothesis. A hint that does not lock
//! within its dwell (or `fail_frames` failed frames) is not tried again in
//! this pass, and the scan resumes where it was. The ordinary scan keeps
//! running underneath (it also sets the pilots the frame sync needs to
//! find the data headers): MODCOD x pilots in `order`, with the dwell
//! lengthened by `pls_count` frames and the early move after `fail_frames +
//! pls_count` failed frames, so that the decoder can be heard first. A
//! code this receiver cannot decode (8PSK and up, short frames) is
//! reported ([`ScanStatus::unsupported`]), not tried.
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

use plutosat_dsp::dvbs2::rx::{PlsDecode, PLS_CODE_MASK, PLS_CONF, PLS_VALID};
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
    /// Use the core's PLS decoder when it has one (core >= 1.2).
    pub pls: bool,
    /// Equal confident PLS decodes in a row that count as a detection.
    pub pls_count: u32,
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
            pls: true,
            pls_count: 3,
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
        if !(1..=100).contains(&self.pls_count) {
            return Err("scan.pls_count must be 1..100".into());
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
    /// The PLS decoder's latest detection since the previous update (a new
    /// decode that completes or continues `pls_count` equal confident
    /// decodes of data headers in a row).
    pub pls: Option<PlsDecode>,
}

/// The scan's PLS detections: `count` equal confident decodes of data
/// headers in a row. Feed it PLS_DATA readings; it counts new decodes only
/// (by the COUNT field).
#[derive(Debug, Clone, Copy)]
pub struct PlsRun {
    count: u32,
    n0: u16,
    n: u32,
    code: u32,
}

impl PlsRun {
    /// Start with the current PLS_DATA value (decodes before it are old).
    pub fn new(count: u32, pls_data: u32) -> PlsRun {
        PlsRun { count: count.max(1), n0: (pls_data >> 16) as u16, n: 0, code: 0 }
    }

    /// A PLS_DATA reading: the decoded code when it brings a new decode
    /// that completes (or continues) `count` equal decodes in a row.
    pub fn update(&mut self, pls_data: u32) -> Option<PlsDecode> {
        let n = (pls_data >> 16) as u16;
        if n == self.n0 {
            return None;
        }
        self.n0 = n;
        let c = pls_data & PLS_CODE_MASK;
        self.n = if self.n > 0 && c == self.code { self.n + 1 } else { 1 };
        self.code = c;
        (self.n >= self.count).then(|| PlsDecode::from_reg(self.code | PLS_VALID | PLS_CONF | (n as u32) << 16))
    }

    /// Equal decodes in a row so far.
    pub fn run(&self) -> u32 {
        self.n
    }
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
    /// The scan takes hints from the PLS decoder.
    pub pls: bool,
    /// The current hypothesis is a PLS hint (not the scan's own next step).
    pub detected: bool,
    /// The PLS decoder detected a MODCOD this receiver cannot decode
    /// (e.g. "8psk2/3", "qpsk3/4 short").
    pub unsupported: Option<String>,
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
    /// PLS mode (the core decodes the PLHEADERs).
    pls: bool,
    /// The last PLS detection, if it was a code this receiver decodes.
    pub detected: Option<Hyp>,
    /// The PLS hint being tried (it is `current`).
    hint: Option<Hyp>,
    /// Hints that did not lock in this pass.
    failed_hints: Vec<Hyp>,
    /// The last PLS detection was a code this receiver cannot decode.
    pub unsupported: Option<String>,
}

impl Scanner {
    /// A scan starting now (`t`): load [`Scanner::current`]. `pls`: the
    /// core has the PLS decoder (used if `cfg.pls`).
    pub fn new(cfg: ScanCfg, sym_rate: f64, t: f64, pls: bool) -> Scanner {
        let pls = pls && cfg.pls;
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
            pls,
            detected: None,
            hint: None,
            failed_hints: Vec::new(),
            unsupported: None,
        }
    }

    /// Whether the scan uses the PLS decoder.
    pub fn uses_pls(&self) -> bool {
        self.pls
    }

    /// Equal decodes a PLS detection needs.
    pub fn pls_count(&self) -> u32 {
        self.cfg.pls_count
    }

    /// A PLS detection: Some(hypothesis) to try now when it is a decodable
    /// code other than the current one that has not failed in this pass.
    fn pls_detection(&mut self, d: PlsDecode, t: f64) -> Option<Hyp> {
        let Some(m) = d.qpsk() else {
            self.unsupported = Some(format!("{}{}", d.name(), if d.short { " short" } else { "" }));
            return None;
        };
        self.unsupported = None;
        let h = Hyp { modcod: m, pilots: d.pilots };
        self.detected = Some(h);
        if h == self.current || self.failed_hints.contains(&h) {
            return None;
        }
        // resume the scan where it was after the hint (a hint while locked
        // or lost: the transmitter changed; the scan restarts afterwards)
        let resume = match self.phase {
            Phase::Scanning { idx, .. } => idx,
            _ => 0,
        };
        self.hint = Some(h);
        self.phase = Phase::Scanning { idx: resume, since: t };
        self.consec_fail = 0;
        self.current = h;
        Some(h)
    }

    /// Time per hypothesis; with the PLS decoder `pls_count` frames more
    /// (the detection's decodes come after the acquisition).
    pub fn dwell(&self, h: Hyp) -> f64 {
        let n = self.cfg.dwell_frames + if self.pls { self.cfg.pls_count as f64 } else { 0.0 };
        (n * frame_s(h.pilots, self.sym_rate)).clamp(self.cfg.min_dwell_s, self.cfg.max_dwell_s)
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
            self.failed_hints.clear();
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
                self.hint = None;
                self.failed_hints.clear();
            }
            return None;
        }
        if let (true, Some(d)) = (self.pls, o.pls) {
            if let Some(h) = self.pls_detection(d, t) {
                return Some(h);
            }
        }
        if o.fs_locked {
            self.consec_fail += o.failed_frames;
        } else {
            self.consec_fail = 0;
        }
        match self.phase {
            Phase::Scanning { idx, since } => {
                let dwell = self.dwell(self.current);
                // the scan's own hypotheses wait for the decoder's decodes too
                let fails = self.cfg.fail_frames + if self.pls && self.hint.is_none() { self.cfg.pls_count } else { 0 };
                let early = o.fs_locked && self.cfg.fail_frames > 0 && self.consec_fail >= fails;
                if t - since >= dwell || early {
                    if let Some(h) = self.hint.take() {
                        // the hint did not lock: back to the interrupted hypothesis
                        self.failed_hints.push(h);
                        return self.goto(idx, t);
                    }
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
                    self.failed_hints.clear();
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
                pls: self.pls,
                detected: self.hint.is_some(),
                unsupported: self.unsupported.clone(),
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
        let mut s = Scanner::new(cfg, sym_rate, t, false);
        let mut loaded_at = 0.0;
        let tf = frame_s(truth.pilots, sym_rate);
        let acq = 3.0 * tf;
        while t < limit {
            t += dt;
            let el = t - loaded_at;
            let o = if s.current == truth && el > acq {
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls: None }
            } else if el > acq {
                Obs { fs_locked: true, ok_frames: 0, failed_frames: (dt / tf).ceil() as u32, pls: None }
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
        let s = Scanner::new(ScanCfg::default(), 333e3, 0.0, false);
        let h = Hyp { modcod: m("qpsk1/2"), pilots: false };
        assert!((s.dwell(h) - 8.0 * 32490.0 / 333e3).abs() < 1e-9);
        let s = Scanner::new(ScanCfg::default(), 2e6, 0.0, false);
        assert_eq!(s.dwell(h), 0.3);
        // a slow rate: about 1 s per frame, capped at max_dwell_s
        let s = Scanner::new(ScanCfg::default(), 33e3, 0.0, false);
        assert!((s.dwell(h) - 8.0 * 32490.0 / 33e3).abs() < 1e-9);
        let s = Scanner::new(ScanCfg { dwell_frames: 20.0, ..Default::default() }, 33e3, 0.0, false);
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
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, false);
        let truth = s.list[5];
        while s.current != truth {
            let t = match s.phase {
                Phase::Scanning { since, .. } => since + 1.0,
                _ => unreachable!(),
            };
            s.update(t, Obs::default());
        }
        let t0 = 100.0;
        s.update(t0, Obs { fs_locked: true, ok_frames: 3, failed_frames: 0, pls: None });
        assert_eq!(s.phase, Phase::Locked);
        assert!(s.status(t0).is_none());
        // frames stop decoding (frame sync still locked): lost after ~1 s,
        // rescan after relock_s more
        assert_eq!(s.update(t0 + 0.5, Obs { fs_locked: true, ..Default::default() }), None);
        assert_eq!(s.phase, Phase::Locked);
        s.update(t0 + 1.1, Obs { fs_locked: true, ..Default::default() });
        assert!(matches!(s.phase, Phase::Lost { .. }));
        // comes back within relock_s: locked again without a rescan
        s.update(t0 + 3.0, Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls: None });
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

    /// The PL core with the PLS decoder: frame sync locks after `acq` on
    /// every hypothesis; with the right pilots every frame's header is
    /// decoded (`code`), a detection after `pls_count` frames.
    fn run_pls(truth: Hyp, code: PlsDecode, sym_rate: f64, cfg: ScanCfg, limit: f64) -> (f64, Scanner, u32) {
        let mut t = 0.0;
        let dt = 0.05;
        let mut s = Scanner::new(cfg, sym_rate, t, true);
        let mut loaded_at = 0.0;
        let tf = frame_s(truth.pilots, sym_rate);
        let acq = 3.0 * tf;
        let mut loads = 0;
        while t < limit {
            t += dt;
            let el = t - loaded_at;
            let pls = (s.current.pilots == truth.pilots && el > acq + s.pls_count() as f64 * tf).then_some(code);
            let o = if s.current == truth && el > acq {
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls }
            } else if el > acq {
                Obs { fs_locked: true, ok_frames: 0, failed_frames: (dt / tf).ceil() as u32, pls }
            } else {
                Obs::default()
            };
            if s.update(t, o).is_some() {
                loaded_at = t;
                loads += 1;
            }
            if s.phase == Phase::Locked {
                return (t, s, loads);
            }
        }
        (f64::INFINITY, s, loads)
    }

    fn code_of(h: Hyp) -> PlsDecode {
        PlsDecode { modcod: h.modcod.modcod(), pilots: h.pilots, confident: true, valid: true, ..Default::default() }
    }

    #[test]
    fn pls_finds_every_hypothesis_in_two_steps() {
        let cfg = ScanCfg::default();
        for mc in Modcod::all() {
            for pilots in [false, true] {
                let truth = Hyp { modcod: mc, pilots };
                let (t, s, loads) = run_pls(truth, code_of(truth), 1e6, cfg.clone(), 60.0);
                assert!(t.is_finite(), "{mc} pilots {pilots} not found");
                assert_eq!(s.current, truth);
                assert_eq!(s.count(), 22);
                // at most: pilots toggled once (the scan's second step), then the hint
                assert!(loads <= 2, "{mc} {pilots}: {loads} loads");
                let tf = frame_s(pilots, 1e6);
                assert!(t < s.dwell(truth) + 2.0 * (3.0 * tf + 3.0 * tf) + 0.3, "{mc} {pilots}: {t}");
            }
        }
    }

    #[test]
    fn pls_wrong_hint_falls_back_to_the_scan() {
        // the decoder misreads qpsk3/4 pilots as qpsk3/5 pilots: the hint is
        // tried, fails, is not tried again; the scan finds qpsk3/4 itself
        let truth = Hyp { modcod: m("qpsk3/4"), pilots: true };
        let wrong = Hyp { modcod: m("qpsk3/5"), pilots: true };
        let (t, s, loads) = run_pls(truth, code_of(wrong), 1e6, ScanCfg::default(), 60.0);
        assert!(t.is_finite(), "not found");
        assert_eq!(s.current, truth);
        assert!(loads >= 3, "{loads}");
        // qpsk3/4 is the 2nd MODCOD of the order: pilots on is the 4th step
        assert!(t < 10.0 * s.dwell(truth), "{t}");
        // unsupported codes (a misread 32APSK) are reported, never tried
        let d32 = PlsDecode { modcod: 25, pilots: true, confident: true, valid: true, ..Default::default() };
        let (t, s, _) = run_pls(truth, d32, 1e6, ScanCfg::default(), 60.0);
        assert!(t.is_finite() && s.current == truth);
        assert_eq!(s.unsupported.as_deref(), Some("32apsk4/5"));
    }

    #[test]
    fn pls_hint_counts_only_with_decoded_frames() {
        let truth = Hyp { modcod: m("qpsk3/4"), pilots: true };
        let mut s = Scanner::new(ScanCfg::default(), 333e3, 0.0, true);
        assert!(s.uses_pls());
        assert_eq!(s.status(0.0).unwrap().count, 22);
        // a detection: tried at once, not locked
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 1, pls: Some(code_of(truth)) };
        assert_eq!(s.update(0.5, o), Some(truth));
        let st = s.status(0.5).unwrap();
        assert!(st.detected && st.pls && st.unsupported.is_none());
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
        // its frames keep failing: after fail_frames the scan resumes at its step 0
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 5, pls: Some(code_of(truth)) };
        assert_eq!(s.update(0.6, o), Some(Hyp { modcod: m("qpsk2/3"), pilots: false }));
        assert!(!s.status(0.6).unwrap().detected);
        // the same hint again: not tried in this pass
        assert_eq!(s.update(0.7, Obs { pls: Some(code_of(truth)), ..Default::default() }), None);
        // 8PSK: reported, not tried
        let d = PlsDecode { modcod: 13, pilots: false, confident: true, valid: true, ..Default::default() };
        assert_eq!(s.update(0.8, Obs { pls: Some(d), ..Default::default() }), None);
        assert_eq!(s.status(0.8).unwrap().unsupported.as_deref(), Some("8psk2/3"));
        // short frames are not supported either
        let d = PlsDecode { short: true, ..code_of(truth) };
        s.update(0.9, Obs { pls: Some(d), ..Default::default() });
        assert_eq!(s.status(0.9).unwrap().unsupported.as_deref(), Some("qpsk3/4 short"));
        // another hint that decodes: locked
        let h2 = Hyp { modcod: m("qpsk1/2"), pilots: true };
        assert_eq!(s.update(1.0, Obs { pls: Some(code_of(h2)), ..Default::default() }), Some(h2));
        s.update(1.2, Obs { fs_locked: true, ok_frames: 3, ..Default::default() });
        assert_eq!(s.phase, Phase::Locked);
        // locked, then the transmitter changes MODCOD: the hint is tried at once
        let new = Hyp { modcod: m("qpsk5/6"), pilots: false };
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 2, pls: Some(code_of(new)) };
        assert_eq!(s.update(2.5, o), Some(new));
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
    }

    #[test]
    fn pls_disabled_or_old_core_scans_all() {
        let s = Scanner::new(ScanCfg { pls: false, ..Default::default() }, 1e6, 0.0, true);
        assert!(!s.uses_pls());
        assert_eq!(s.count(), 22);
        let s = Scanner::new(ScanCfg::default(), 1e6, 0.0, false);
        assert_eq!(s.count(), 22);
        assert!(!s.status(0.0).unwrap().pls);
        // detections are ignored without PLS mode
        let mut s = s;
        let o = Obs { fs_locked: true, pls: Some(code_of(Hyp { modcod: m("qpsk9/10"), pilots: true })), ..Default::default() };
        assert_eq!(s.update(0.01, o), None);
    }

    #[test]
    fn pls_run() {
        use plutosat_dsp::dvbs2::rx::PLS_PILOTS;
        let w = |code: u32, n: u32| code | PLS_VALID | PLS_CONF | n << 16;
        let mut d = PlsRun::new(3, w(7, 5));
        assert_eq!(d.update(w(7, 5)), None, "old decode");
        assert_eq!(d.update(w(7, 6)), None);
        assert_eq!(d.update(w(7, 6)), None, "no new decode");
        assert_eq!(d.update(w(7 | PLS_PILOTS, 7)), None, "another code starts a new run");
        assert_eq!(d.run(), 1);
        assert_eq!(d.update(w(7 | PLS_PILOTS, 8)), None);
        let r = d.update(w(7 | PLS_PILOTS, 9)).unwrap();
        assert_eq!((r.modcod, r.pilots, r.short, r.name(), r.qpsk()), (7, true, false, "qpsk3/4", Modcod::from_modcod(7)));
        assert_eq!(d.update(w(7 | PLS_PILOTS, 9)), None, "only on new decodes");
        assert!(d.update(w(7 | PLS_PILOTS, 10)).is_some());
        // the count wraps
        let mut d = PlsRun::new(1, w(1, 0xFFFF));
        assert_eq!(d.update(w(13, 0)).unwrap().qpsk(), None, "8psk2/3");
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
