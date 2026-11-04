//! MODCOD "auto": the software scan over the QPSK MODCOD x pilots
//! hypotheses (the PL frame sync must be told the PLHEADER to correlate).
//!
//! With the RX core's PLS decoder (VERSION >= 1.2, [`Scanner::new`] `pls`)
//! the hardware reads MODCOD, frame size and pilots from the PLHEADERs that
//! the frame sync finds; it needs the right pilots for that (they set the
//! frame length), and with the wrong ones it may tag symbols that are not
//! headers. The slot feeds the decodes through the rule of `dvbs2-rx
//! --detect` ([`PlsDetector`], without its pilots flip: the scan steps
//! itself): a confident decode of a QPSK normal-frame code other than the
//! loaded one (the first since the load, or the same one twice in a row)
//! is a hint ([`Obs::pls`]), tried at once; it counts only when frames
//! decode, as any hypothesis. A decode of the loaded code confirms it
//! ([`Obs::pls_confirm`]). Hints and confirmed hypotheses are not ended
//! early by failed frames (after a restart the first frames often fail
//! while the loops settle): a hint gets the PLS dwell ([`PlsDetector::dwell_s`],
//! at least the scan's dwell) to be confirmed, a confirmed hypothesis
//! [`CONFIRMED_DWELLS`] dwells, less when the confirming decodes stop for
//! a PLS dwell. A hint that does not lock goes back to the hypothesis it
//! interrupted; unconfirmed (with nearly identical frames, e.g. a TS of
//! null packets, about half the restarts of RX core 1.3 with the right code
//! go wrong: frame sync locked, every frame failing, no header decoded) it
//! may be tried again, up to [`HINT_TRIES`] times per
//! pass; confirmed but not decoding (a misread code) not in this pass.
//! A hint that ends with that false lock's signature (frame sync locked,
//! at least `fail_frames` failed frames, no PLS decode of a QPSK code with
//! its pilots since it was loaded) is restarted in place, up to [`RESTARTS`] times in a row (each a
//! try), instead of going back: the decoder named its code with these
//! pilots a moment ago, so the restart is the likelier way to its headers
//! (the interrupted hypothesis, with the same pilots, tends to lock falsely
//! as well).
//! The ordinary scan keeps running underneath (it also sets the pilots the
//! frame sync needs):
//! MODCOD x pilots in `order`, with the dwell lengthened by `pls_count`
//! frames and the early move after `fail_frames + pls_count` failed frames.
//! A code this receiver cannot decode (8PSK and up, short frames; `2 x
//! pls_count` equal decodes) is reported ([`ScanStatus::unsupported`]), not
//! tried. After a loss of lock the found code is kept for `relock_s`; with
//! the PLS decoder its pilots are flipped after each [`PlsDetector::dwell_s`]
//! without a confirming decode (the transmitter switched its pilots: the
//! frame sync needs them to find the headers of the new code); a false
//! lock's signature on the found code's own pilots restarts it once in
//! place before the flip (a fade with a false re-acquisition).
//! [`Scanner::restarts`] counts the restarts in place (the slot's
//! `counters.watchdog`, the scan's counterpart of the fixed-MODCOD
//! watchdog in `watchdog.rs`).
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

use plutosat_dsp::dvbs2::rx::{PlsDecode, PlsDetector};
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
    /// PLS decodes of the loaded code that count as a detection (the
    /// `--detect-count` of dvbs2-rx); codes this receiver cannot decode are
    /// reported after 2 x pls_count equal decodes in a row.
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
    /// The PLS decoder's latest detection since the previous update: a
    /// hint ([`PlsDetector`] asks for another code) or a detection (of a
    /// code this receiver cannot decode, or of the loaded one).
    pub pls: Option<PlsDecode>,
    /// A PLS decode of the loaded code since the previous update.
    pub pls_confirm: bool,
    /// A confident PLS decode of a QPSK normal-frame data header with the
    /// loaded pilots (any code rate) since the previous update: the frame
    /// sync is on headers. (A false lock on nearly identical frames may
    /// decode its wrong symbols consistently, but as other codes.)
    pub pls_decode: bool,
}

/// A hypothesis that the PLS decoder confirms gets at most this many dwells.
pub const CONFIRMED_DWELLS: f64 = 3.0;

/// Tries of a hint per pass when the decoder does not confirm it.
pub const HINT_TRIES: u32 = 8;

/// Restarts in place of a hint with a false lock's signature, in a row.
pub const RESTARTS: u32 = 4;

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
    /// Hints that did not lock in this pass: tries without a confirming
    /// decode (the frame sync caught something else), or HINT_TRIES when
    /// the decoder confirmed it but its frames did not decode.
    failed_hints: Vec<(Hyp, u32)>,
    /// The last PLS detection was a code this receiver cannot decode.
    pub unsupported: Option<String>,
    /// The PLS decoder confirmed the loaded hypothesis: last such decode.
    confirmed: Option<f64>,
    /// The hypothesis found (Locked, Lost: `current` may have flipped pilots).
    found: Hyp,
    /// Lost: since this time without a confirming decode (or a flip).
    lost_ref: f64,
    /// The loaded hypothesis so far: frame sync seen locked, failed frames
    /// while locked, a PLS decode heard.
    load_fs: bool,
    load_failed: u32,
    load_heard: bool,
    /// Restarts in place of the current hint, or of the found code since
    /// the last flip (Lost).
    in_place: u32,
    /// Restarts in place on a false lock's signature so far.
    pub restarts: u64,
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
            found: list[0],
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
            confirmed: None,
            lost_ref: t,
            load_fs: false,
            load_failed: 0,
            load_heard: false,
            in_place: 0,
            restarts: 0,
        }
    }

    /// The loaded hypothesis shows the RX core's false lock: frame sync
    /// locked, its frames failing, not a single PLS decode.
    fn false_lock(&self) -> bool {
        self.pls && self.load_fs && !self.load_heard && self.load_failed >= self.cfg.fail_frames.max(1)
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
        if h == self.current || self.failed_hints.iter().any(|(x, n)| *x == h && *n >= HINT_TRIES) {
            return None;
        }
        // resume the scan where it was after the hint (a hint while locked
        // or lost: the transmitter changed; the scan restarts afterwards)
        let resume = match self.phase {
            Phase::Scanning { idx, .. } => idx,
            _ => 0,
        };
        self.hint = Some(h);
        self.in_place = 0;
        self.phase = Phase::Scanning { idx: resume, since: t };
        self.consec_fail = 0;
        self.confirmed = None;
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
        self.confirmed = None;
        let h = self.list[idx];
        let changed = h != self.current;
        self.current = h;
        changed.then_some(h)
    }

    /// Feed an observation at time `t`; returns a hypothesis to load into
    /// the core (restart it) when that changes, or the loaded one to
    /// restart it in place.
    pub fn update(&mut self, t: f64, o: Obs) -> Option<Hyp> {
        self.load_heard |= o.pls_decode || o.pls_confirm || o.pls.is_some();
        if o.fs_locked {
            self.load_fs = true;
            self.load_failed += o.failed_frames;
        }
        let load = self.step(t, o);
        if load.is_some() {
            (self.load_fs, self.load_failed, self.load_heard) = (false, 0, false);
        }
        load
    }

    fn step(&mut self, t: f64, o: Obs) -> Option<Hyp> {
        if o.ok_frames > 0 {
            self.last_ok = t;
            self.consec_fail = 0;
            self.in_place = 0;
            if self.phase != Phase::Locked {
                self.phase = Phase::Locked;
                self.hint = None;
                self.failed_hints.clear();
                self.found = self.current;
            }
            return None;
        }
        if let (true, Some(d)) = (self.pls, o.pls) {
            if let Some(h) = self.pls_detection(d, t) {
                return Some(h);
            }
        }
        if self.pls && o.pls_confirm {
            self.confirmed = Some(t);
            self.lost_ref = t;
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
                // a hint, or confirmed by the PLS decoder: the core finds its
                // headers; its first frames may fail while the loops settle
                // (0.1-0.6 s at 1 MS/s): no early move, CONFIRMED_DWELLS
                let pls_dwell = PlsDetector::dwell_s(self.sym_rate).max(dwell);
                let done = match (self.hint.is_some(), self.confirmed) {
                    (_, Some(c)) => t - since >= CONFIRMED_DWELLS * dwell || t - c >= pls_dwell,
                    (true, None) => t - since >= pls_dwell,
                    (false, None) => t - since >= dwell || early,
                };
                if done {
                    if let Some(h) = self.hint.take() {
                        // the hint did not lock: back to the interrupted
                        // hypothesis. Without a confirming decode the frame
                        // sync caught something else (it happens after a
                        // restart): it may be tried again; confirmed but
                        // not decoding (a misread code): not in this pass
                        let n = if self.confirmed.is_some() { HINT_TRIES } else { 1 };
                        let tries = match self.failed_hints.iter_mut().find(|(x, _)| *x == h) {
                            Some((_, k)) => {
                                *k += n;
                                *k
                            }
                            None => {
                                self.failed_hints.push((h, n));
                                n
                            }
                        };
                        // the false lock of the RX core: restart the hint
                        if self.confirmed.is_none() && self.false_lock() && self.in_place < RESTARTS && tries < HINT_TRIES {
                            self.in_place += 1;
                            self.restarts += 1;
                            self.hint = Some(h);
                            self.phase = Phase::Scanning { idx, since: t };
                            self.consec_fail = 0;
                            return Some(h);
                        }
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
                    self.lost_ref = t;
                }
                None
            }
            Phase::Lost { since } => {
                if t - since >= self.cfg.relock_s {
                    // start over with the found MODCOD first
                    let (found, loaded) = (self.found, self.current);
                    if let Some(p) = self.list.iter().position(|h| *h == found) {
                        let h = self.list.remove(p);
                        self.list.insert(0, h);
                    }
                    self.pass = 1;
                    self.phase = Phase::Scanning { idx: 0, since: t };
                    self.consec_fail = 0;
                    self.current = self.list[0];
                    self.failed_hints.clear();
                    self.confirmed = None;
                    return Some(self.current).filter(|h| *h != loaded);
                }
                if self.pls && t - self.lost_ref >= PlsDetector::dwell_s(self.sym_rate) {
                    self.lost_ref = t;
                    // a false lock on the found code's pilots: once in place
                    if self.current == self.found && self.false_lock() && self.in_place == 0 {
                        self.in_place = 1;
                        self.restarts += 1;
                        return Some(self.current);
                    }
                    // no header of the found code: the other pilots
                    self.in_place = 0;
                    self.current.pilots = !self.current.pilots;
                    return Some(self.current);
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
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls: None, ..Default::default() }
            } else if el > acq {
                Obs { fs_locked: true, ok_frames: 0, failed_frames: (dt / tf).ceil() as u32, pls: None, ..Default::default() }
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
        s.update(t0, Obs { fs_locked: true, ok_frames: 3, failed_frames: 0, pls: None, ..Default::default() });
        assert_eq!(s.phase, Phase::Locked);
        assert!(s.status(t0).is_none());
        // frames stop decoding (frame sync still locked): lost after ~1 s,
        // rescan after relock_s more
        assert_eq!(s.update(t0 + 0.5, Obs { fs_locked: true, ..Default::default() }), None);
        assert_eq!(s.phase, Phase::Locked);
        s.update(t0 + 1.1, Obs { fs_locked: true, ..Default::default() });
        assert!(matches!(s.phase, Phase::Lost { .. }));
        // comes back within relock_s: locked again without a rescan
        s.update(t0 + 3.0, Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls: None, ..Default::default() });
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
            // a decode of the loaded code confirms it
            let pls_confirm = pls.is_some_and(|d| !d.differs(s.current.modcod, s.current.pilots));
            let o = if s.current == truth && el > acq {
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls, pls_confirm, pls_decode: pls.is_some() }
            } else if el > acq {
                Obs { fs_locked: true, ok_frames: 0, failed_frames: (dt / tf).ceil() as u32, pls, pls_confirm, pls_decode: pls.is_some() }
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
        // tried, confirmed by the decoder but its frames fail; not tried
        // again; the scan finds qpsk3/4 itself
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
    fn pls_hint_retried_after_bad_acquisitions() {
        // on the board (RX core 1.3, a TS of null packets) about half the
        // restarts with the right MODCOD / pilots go wrong: the frame sync locks at once, every frame
        // fails and the PLS decoder finds no header, for seconds. Here the
        // first 4 loads of the transmitted code do; the hint comes back from
        // the next hypothesis with the right pilots and is tried again
        let truth = Hyp { modcod: m("qpsk1/4"), pilots: true };
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        let tf = frame_s(true, 1e6);
        let (mut t, mut loaded_at, mut bad_left, mut loads) = (0.0, 0.0, 4, 0);
        let mut bad = false;
        while s.phase != Phase::Locked && t < 30.0 {
            t += 0.01;
            let el = t - loaded_at;
            let o = if s.current.pilots != truth.pilots || el < 3.0 * tf {
                Obs::default()
            } else if s.current == truth && !bad {
                Obs { fs_locked: true, ok_frames: 1, pls_confirm: true, ..Default::default() }
            } else if s.current == truth {
                Obs { fs_locked: true, failed_frames: 1, ..Default::default() }
            } else {
                Obs { fs_locked: true, failed_frames: 1, pls: Some(code_of(truth)), ..Default::default() }
            };
            if let Some(h) = s.update(t, o) {
                loaded_at = t;
                loads += 1;
                bad = h == truth && bad_left > 0;
                bad_left -= bad as u32;
            }
        }
        assert_eq!((s.phase, s.current), (Phase::Locked, truth));
        assert_eq!(bad_left, 0);
        assert!(t < 4.0, "{t} s, {loads} loads");
    }

    #[test]
    fn pls_false_lock_restarts_in_place() {
        // 333 kS/s: a hint whose restarts lock falsely (frame sync locked,
        // every frame failing, no PLS decode): restarted in place after the
        // PLS dwell, up to RESTARTS times, then back to the interrupted
        // hypothesis as before
        let truth = Hyp { modcod: m("qpsk1/4"), pilots: true };
        let sr = 333_333.3;
        let mut s = Scanner::new(ScanCfg::default(), sr, 0.0, true);
        let pd = PlsDetector::dwell_s(sr).max(s.dwell(truth));
        let first = s.current;
        let hint = Obs { fs_locked: true, failed_frames: 1, pls: Some(code_of(truth)), pls_decode: true, ..Default::default() };
        assert_eq!(s.update(0.3, hint), Some(truth));
        let bad = Obs { fs_locked: true, failed_frames: 2, ..Default::default() };
        let mut t = 0.3;
        for k in 1..=RESTARTS {
            let t0 = t;
            let mut r = None;
            while r.is_none() && t < t0 + 5.0 {
                t += 0.2;
                r = s.update(t, bad);
            }
            assert_eq!(r, Some(truth), "restart {k}");
            assert!(t - t0 >= pd && t - t0 < pd + 0.2 + 1e-9, "{k}: {}", t - t0);
            assert_eq!(s.restarts, k as u64);
            let st = s.status(t).unwrap();
            assert!(st.detected, "still the hint");
        }
        // the 5th false acquisition in a row: back to the interrupted one
        let t0 = t;
        let mut r = None;
        while r.is_none() && t < t0 + 5.0 {
            t += 0.2;
            r = s.update(t, bad);
        }
        assert_eq!((r, s.restarts), (Some(first), RESTARTS as u64));
        // a hint that hears decodes (another code, no hint) or sees no lock
        // is no false lock: back at once
        for o in [
            Obs { fs_locked: true, failed_frames: 2, pls_decode: true, ..Default::default() },
            Obs { fs_locked: false, ..Default::default() },
        ] {
            assert_eq!(s.update(t + 0.01, hint), Some(truth));
            let t0 = t;
            let mut r = None;
            while r.is_none() && t < t0 + 5.0 {
                t += 0.2;
                r = s.update(t, o);
            }
            assert_eq!((r, s.restarts), (Some(first), RESTARTS as u64), "{o:?}");
        }
        // 7 tries of the hint so far: the 8th gets no restart in place
        assert_eq!(s.update(t + 0.01, hint), Some(truth));
        let t0 = t;
        let mut r = None;
        while r.is_none() && t < t0 + 5.0 {
            t += 0.2;
            r = s.update(t, bad);
        }
        assert_eq!((r, s.restarts), (Some(first), RESTARTS as u64));
        // a restart that acquires right: locked
        let mut s = Scanner::new(ScanCfg::default(), sr, 0.0, true);
        assert_eq!(s.update(0.3, hint), Some(truth));
        let mut t = 0.3;
        while s.restarts == 0 {
            t += 0.2;
            s.update(t, bad);
        }
        s.update(t + 0.4, Obs { fs_locked: true, ok_frames: 2, pls_confirm: true, ..Default::default() });
        assert_eq!((s.phase, s.current, s.restarts), (Phase::Locked, truth, 1));
        // the old core (no PLS decoder) never restarts in place
        let mut s = Scanner::new(ScanCfg::default(), sr, 0.0, false);
        for k in 1..200 {
            s.update(k as f64 * 0.2, bad);
        }
        assert_eq!(s.restarts, 0);
    }

    #[test]
    fn pls_lost_restarts_a_false_relock_once() {
        // locked on qpsk3/4 pilots at 1 MS/s; a fade; the frame sync comes
        // back on a false lock with the found pilots: restarted in place
        // once (not flipped), then the pilots flip as before
        let found = Hyp { modcod: m("qpsk2/3"), pilots: false };
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        s.update(0.2, Obs { fs_locked: true, ok_frames: 2, ..Default::default() });
        assert_eq!(s.phase, Phase::Locked);
        s.update(1.3, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        let dw = PlsDetector::dwell_s(1e6);
        let bad = Obs { fs_locked: true, failed_frames: 3, ..Default::default() };
        let mut t = 1.3;
        let mut loads = vec![];
        while loads.len() < 4 {
            t += 0.05;
            if let Some(h) = s.update(t, bad) {
                loads.push(h);
            }
        }
        assert!(t < 1.3 + 4.0 * (dw + 0.05) + 0.01, "{t}");
        let flipped = Hyp { pilots: true, ..found };
        // 1 dwell: in place; 2: flipped (the false lock signature on the
        // other pilots does not restart them); 3: back; 4: in place again
        assert_eq!(loads, vec![found, flipped, found, found]);
        assert_eq!(s.restarts, 2);
        // a decode of the loaded code (a fade, the headers are there): no
        // restarts, no flips
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        s.update(0.2, Obs { fs_locked: true, ok_frames: 2, ..Default::default() });
        s.update(1.3, Obs::default());
        for k in 1..100 {
            let o = Obs { fs_locked: true, failed_frames: 1, pls_confirm: k % 5 == 0, pls_decode: k % 5 == 0, ..Default::default() };
            assert_eq!(s.update(1.3 + k as f64 * 0.04, o), None);
        }
        assert_eq!(s.restarts, 0);
    }

    #[test]
    fn pls_hint_counts_only_with_decoded_frames() {
        let truth = Hyp { modcod: m("qpsk3/4"), pilots: true };
        let mut s = Scanner::new(ScanCfg::default(), 333e3, 0.0, true);
        assert!(s.uses_pls());
        assert_eq!(s.status(0.0).unwrap().count, 22);
        // a detection: tried at once, not locked
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 1, pls: Some(code_of(truth)), ..Default::default() };
        assert_eq!(s.update(0.5, o), Some(truth));
        let st = s.status(0.5).unwrap();
        assert!(st.detected && st.pls && st.unsupported.is_none());
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
        // its frames keep failing, no confirming decode (the frame sync
        // caught something else, whose headers decode now and then as
        // codes that are no hint): no early move, after the PLS dwell the
        // scan resumes at its step 0; the hint may be tried HINT_TRIES times
        let pd = PlsDetector::dwell_s(333e3).max(s.dwell(truth));
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 5, pls_decode: true, ..Default::default() };
        let mut t0 = 0.5;
        for k in 0..HINT_TRIES {
            assert_eq!(s.update(t0 + 0.1, o), None, "try {k}");
            assert_eq!(s.update(t0 + pd - 0.01, o), None);
            assert_eq!(s.update(t0 + pd + 0.01, o), Some(Hyp { modcod: m("qpsk2/3"), pilots: false }));
            assert!(!s.status(t0 + pd + 0.01).unwrap().detected);
            t0 += pd + 0.1;
            let r = s.update(t0, Obs { pls: Some(code_of(truth)), ..Default::default() });
            assert_eq!(r, (k + 1 < HINT_TRIES).then_some(truth), "try {k}");
        }
        // not in this pass any more
        assert_eq!(s.update(t0 + 0.1, Obs { pls: Some(code_of(truth)), ..Default::default() }), None);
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
        let o = Obs { fs_locked: true, ok_frames: 0, failed_frames: 2, pls: Some(code_of(new)), ..Default::default() };
        assert_eq!(s.update(2.5, o), Some(new));
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
    }

    #[test]
    fn pls_hint_and_confirmed_wait_for_their_frames() {
        // 1 MS/s: dwell (8 + 3) x 32.49 ms = 0.357 s, the PLS dwell 0.5 s.
        // A hint's first frames may fail while the loops settle: no early
        // move; without a confirming decode it ends after the PLS dwell
        // (decodes of codes that are no hint come in: not the false lock of
        // pls_false_lock_restarts_in_place)
        let truth = Hyp { modcod: m("qpsk1/4"), pilots: true };
        let fail = |confirm: bool| Obs { fs_locked: true, failed_frames: 3, pls_confirm: confirm, pls_decode: true, ..Default::default() };
        let hint = Obs { pls: Some(code_of(truth)), ..Default::default() };
        let run = |s: &mut Scanner, t0: f64, confirm: &dyn Fn(f64) -> bool| -> f64 {
            let mut t = t0;
            while t < t0 + 5.0 {
                t += 0.01;
                if s.update(t, fail(confirm(t))).is_some() {
                    return t - t0;
                }
            }
            f64::INFINITY
        };
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        let dwell = s.dwell(truth);
        assert_eq!(s.update(0.1, hint), Some(truth));
        let el = run(&mut s, 0.1, &|_| false);
        assert!((el - 0.5).abs() < 0.011, "{el}");
        // tried again (the frame sync may catch the headers after a restart)
        assert_eq!(s.update(1.0, hint), Some(truth));
        // confirmed: CONFIRMED_DWELLS dwells while the decodes go on
        let el = run(&mut s, 1.0, &|_| true);
        assert!((el - CONFIRMED_DWELLS * dwell).abs() < 0.011, "{el}");
        // a confirmed hint that does not decode (a misread code): not again
        assert_eq!(s.update(1.0 + el + 0.01, hint), None);
        // confirmed, then the decodes stop: the PLS dwell after the last one
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        assert_eq!(s.update(0.1, hint), Some(truth));
        let el = run(&mut s, 0.1, &|t| t < 0.25);
        assert!((el - 0.65).abs() < 0.011, "{el}");
        // the scan's own hypothesis: early move after fail_frames + pls_count
        // failed frames, unless the decoder confirms it
        let first = Hyp { modcod: m("qpsk2/3"), pilots: false };
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        assert_eq!(s.update(0.05, fail(false)), None);
        assert_eq!(s.update(0.06, fail(false)), None);
        assert_eq!(s.update(0.07, fail(false)), Some(Hyp { pilots: true, ..first }), "9 failed frames: moves on");
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        let dwell = s.dwell(first);
        let el = run(&mut s, 0.0, &|_| true);
        assert!((el - CONFIRMED_DWELLS * dwell).abs() < 0.011, "{el}");
        // a confirmation of the previous hypothesis does not carry over
        assert_eq!(s.current, Hyp { pilots: true, ..first });
        assert_eq!(s.update(1.2, fail(false)), None);
        assert_eq!(s.update(1.21, fail(false)), None);
        assert!(s.update(1.22, fail(false)).is_some());
    }

    #[test]
    fn pls_lost_flips_the_pilots() {
        let cfg = ScanCfg::default();
        let found = Hyp { modcod: m("qpsk2/3"), pilots: false };
        let mut s = Scanner::new(cfg.clone(), 1e6, 0.0, true);
        assert_eq!(s.current, found);
        s.update(0.2, Obs { fs_locked: true, ok_frames: 2, ..Default::default() });
        assert_eq!(s.phase, Phase::Locked);
        // the transmitter goes off, comes back with pilots: no decodes of the
        // loaded code (the frame sync needs the pilots)
        s.update(1.3, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        let dw = PlsDetector::dwell_s(1e6);
        assert_eq!(dw, 0.5);
        assert_eq!(s.update(1.3 + dw - 0.01, Obs::default()), None);
        let flipped = Hyp { pilots: true, ..found };
        assert_eq!(s.update(1.3 + dw + 0.01, Obs::default()), Some(flipped));
        // its frames decode: locked again, on the new pilots
        s.update(2.0, Obs { fs_locked: true, ok_frames: 1, ..Default::default() });
        assert_eq!((s.phase, s.current), (Phase::Locked, flipped));
        // lost again: a decode of the loaded code (a fade, the headers are
        // there) postpones the flip; without decodes they alternate
        s.update(3.1, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        assert_eq!(s.update(3.5, Obs { pls_confirm: true, ..Default::default() }), None);
        assert_eq!(s.update(3.9, Obs::default()), None);
        assert_eq!(s.update(4.01, Obs::default()), Some(found));
        assert_eq!(s.update(4.52, Obs::default()), Some(flipped));
        // after relock_s: the scan starts over with the found code first
        // (loaded again: the core has the other pilots now)
        let mut t = 4.52;
        let mut last = None;
        while matches!(s.phase, Phase::Lost { .. }) {
            t += 0.05;
            last = s.update(t, Obs::default());
        }
        assert!((t - 3.1 - cfg.relock_s).abs() < 0.06, "{t}");
        assert!(matches!(s.phase, Phase::Scanning { idx: 0, .. }));
        assert_eq!(s.current, flipped, "the found hypothesis first");
        assert_eq!(last, None, "already loaded");
        // without the PLS decoder: no flips
        let mut s = Scanner::new(cfg, 1e6, 0.0, false);
        s.update(0.2, Obs { fs_locked: true, ok_frames: 2, ..Default::default() });
        s.update(1.3, Obs::default());
        for k in 1..40 {
            assert_eq!(s.update(1.3 + k as f64 * 0.1, Obs::default()), None);
        }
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
    fn order() {
        let c = ScanCfg { order: vec!["qpsk9/10".into(), "1/4".into()], ..Default::default() };
        let v = c.modcods();
        assert_eq!(v.len(), 11);
        assert_eq!(v[0], m("qpsk9/10"));
        assert_eq!(v[1], m("qpsk1/4"));
        assert!(ScanCfg { order: vec!["x".into()], ..Default::default() }.validate().is_err());
    }
}
