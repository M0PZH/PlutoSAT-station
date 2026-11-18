//! MODCOD "auto": the software scan over the MODCOD x pilots hypotheses
//! (the PL frame sync must be told the PLHEADER to correlate and the frame
//! length).
//!
//! With the RX core's PLS decoder (VERSION >= 1.2, [`Scanner::new`] `pls`)
//! the hardware reads MODCOD, frame size and pilots from the PLHEADERs that
//! the frame sync finds; it needs the right pilots for that (they set the
//! frame length), and with the wrong ones it may tag symbols that are not
//! headers. The slot feeds the decodes through the rule of `dvbs2-rx
//! --detect` ([`PlsDetector`], without its pilots flip: the scan steps
//! itself): a confident decode of a code the core receives (QPSK normal
//! frames; from RX core 2.1, [`Scanner::with_8psk`], also 8PSK and short
//! frames) other than the loaded one (the first since the load, or the same
//! one twice in a row) is a hint ([`Obs::pls`]), tried at once; it counts only when frames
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
//! round; confirmed but not decoding (a misread code) not in this round.
//! A hint that ends with that false lock's signature (frame sync locked,
//! at least `fail_frames` failed frames, no PLS decode of a receivable code
//! with its pilots since it was loaded) is restarted in place, up to [`RESTARTS`] times in a row (each a
//! try), instead of going back: the decoder named its code with these
//! pilots a moment ago, so the restart is the likelier way to its headers
//! (the interrupted hypothesis, with the same pilots, tends to lock falsely
//! as well).
//! Underneath, the scan sets the pilots the frame sync needs: the header
//! search ([`Mode::Headers`]) alternates two probes, the found MODCOD (else
//! the first of `order`) with its pilots and with the other ones, and
//! waits for the decoder to name the code; a pass of the two that hears no
//! usable header (no hint tried, no confirming decode: a signal too weak
//! for the decoder, a false lock, a code misread as one this receiver
//! cannot decode) is quiet, and `sweep_after` quiet passes in a row start
//! one pass of the full sweep ([`Mode::Sweep`], MODCOD x pilots in
//! `order`), as does a hint confirmed by the decoder whose frames do not
//! decode (a misread code: the decoder names it again, only trying the
//! codes finds the transmitted one); then the header search again. Probes
//! and sweep steps get the dwell lengthened by `pls_count` frames and the
//! early move after `fail_frames + pls_count` failed frames. Without the
//! PLS decoder (or `sweep_after` 0) the sweep runs alone. Hints that did
//! not lock count per round (the header search passes and the sweep that
//! ends them).
//! A code this receiver cannot decode (16APSK and up; 8PSK and short
//! frames before core 2.1; `2 x pls_count` equal decodes) is reported
//! ([`ScanStatus::unsupported`]), not tried.
//!
//! 8PSK and short frames (core 2.1) are found by hints: the probes stay the
//! QPSK normal-frame ones (the first of `order`), whose frame sync finds
//! the headers of any code with the right pilots in its search (the
//! header correlation keeps the SOF and pilot differentials; a short
//! frame's header differs from the normal one in one differential) and
//! has them decoded, although it cannot track a frame length other than
//! the loaded one. 8PSK needs Es/N0 >= ~5.5 dB, far above the PLS
//! decoder's limit (no errors from 0 dB, a few 1e-4 at -2 dB), so a signal
//! the receiver can decode always names itself. The sweep (no usable
//! header for `sweep_after` passes, or no PLS decoder) tries the codes of
//! `order` only: by default the 11 QPSK normal-frame ones, as before, so
//! QPSK takes no longer to find; 8PSK and short codes listed in `order`
//! (e.g. `"8psk2/3"`, `"qpsk1/2 short"`) are swept as well on a 2.1 core
//! (with `scan.pls` false the sweep is the only way to them). After a loss of lock the found code is kept for `relock_s`; with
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
//! from the code's `plframe_symbols(pilots) / sym_rate`), or less when frame sync is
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
use plutosat_dsp::modcod::Modcod;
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
    /// Order of the MODCODs (the 11 QPSK normal-frame ones if empty;
    /// missing ones are appended). 8PSK and short codes (`"8psk2/3"`,
    /// `"qpsk1/2 short"`) are swept when listed here and the core has them
    /// (2.1); otherwise hints find them.
    pub order: Vec<String>,
    /// Use the core's PLS decoder when it has one (core >= 1.2).
    pub pls: bool,
    /// PLS decodes of the loaded code that count as a detection (the
    /// `--detect-count` of dvbs2-rx); codes this receiver cannot decode are
    /// reported after 2 x pls_count equal decodes in a row.
    pub pls_count: u32,
    /// With the PLS decoder: header search passes (pilots off / on) in a
    /// row without a usable header decode before one pass of the full
    /// MODCOD x pilots sweep; 0: always the full sweep (protocol <= 1.8).
    pub sweep_after: u32,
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
            sweep_after: 3,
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
        if self.sweep_after > 100 {
            return Err("scan.sweep_after must be 0..100".into());
        }
        for m in &self.order {
            m.parse::<Modcod>().map_err(|e| format!("scan.order: {e}"))?;
        }
        Ok(())
    }

    /// The codes in scan order: `order`, then the QPSK normal-frame codes
    /// missing from it; with `psk8` false (a core before 2.1) without the
    /// 8PSK and short ones.
    pub fn modcods(&self, psk8: bool) -> Vec<Modcod> {
        let mut v: Vec<Modcod> = Vec::new();
        for m in self.order.iter().filter_map(|s| s.parse::<Modcod>().ok()) {
            if !v.contains(&m) && (psk8 || m.basic()) {
                v.push(m);
            }
        }
        for m in Modcod::all().filter(|m| m.basic()) {
            if !v.contains(&m) {
                v.push(m);
            }
        }
        v
    }
}

/// A code (MODCOD and frame size) + pilots hypothesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hyp {
    pub modcod: Modcod,
    pub pilots: bool,
}

impl std::fmt::Display for Hyp {
    /// As dvbs2-rx names a configuration: `qpsk3/4`, `8psk2/3 pilots short`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}{}", self.modcod.name(), if self.pilots { " pilots" } else { "" }, if self.modcod.short() { " short" } else { "" })
    }
}

impl Hyp {
    /// Its PLFRAME duration in seconds.
    pub fn frame_s(self, sym_rate: f64) -> f64 {
        frame_s(self.modcod, self.pilots, sym_rate)
    }
}

/// PLFRAME duration of a code in seconds.
pub fn frame_s(modcod: Modcod, pilots: bool, sym_rate: f64) -> f64 {
    modcod.plframe_symbols(pilots) as f64 / sym_rate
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
    /// A confident PLS decode of a data header of a code the core receives
    /// with the loaded pilots (any code rate) since the previous update:
    /// the frame sync is on headers. (A false lock on nearly identical frames may
    /// decode its wrong symbols consistently, but as other codes.)
    pub pls_decode: bool,
    /// The latest confident data header decode since the previous update
    /// (any code, any pilots), with its equal decodes in a row: for the
    /// status only.
    pub last: Option<(PlsDecode, u32)>,
}

/// A hypothesis that the PLS decoder confirms gets at most this many dwells.
pub const CONFIRMED_DWELLS: f64 = 3.0;

/// Tries of a hint per round when the decoder does not confirm it.
pub const HINT_TRIES: u32 = 8;

/// Restarts in place of a hint with a false lock's signature, in a row.
pub const RESTARTS: u32 = 4;

/// What the scan steps through while not locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// PLS decoder: a probe per pilot setting (the found MODCOD, else the
    /// first of `order`), waiting for the decoder to name the code.
    Headers,
    /// All MODCOD x pilots hypotheses of `order` (no PLS decoder, or the
    /// fallback after `sweep_after` header search passes without a usable
    /// header decode).
    Sweep,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Headers => "headers",
            Mode::Sweep => "sweep",
        }
    }
}

/// The last confident PLS decode of a data header heard by the scan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastDecode {
    /// "qpsk3/4", "8psk2/3", "reserved29", ...
    pub modcod: String,
    pub pilots: bool,
    pub short: bool,
    /// This receiver decodes it (QPSK normal frames; RX core 2.1: QPSK and
    /// 8PSK, normal and short frames).
    pub supported: bool,
    pub confident: bool,
    /// Equal decodes in a row.
    pub run: u32,
    /// Seconds since it was heard.
    pub age_s: f64,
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
    /// Short FECFRAMEs (1.14).
    pub short: bool,
    pub dwell_s: f64,
    pub elapsed_s: f64,
    /// The scan takes hints from the PLS decoder.
    pub pls: bool,
    /// The current hypothesis is a PLS hint (not the scan's own next step).
    pub detected: bool,
    /// The PLS decoder detected a MODCOD this receiver cannot decode
    /// (e.g. "8psk2/3", "qpsk3/4 short").
    pub unsupported: Option<String>,
    /// "headers" (PLS: the pilots alternate, the decoder names the code)
    /// or "sweep" (every MODCOD x pilots hypothesis).
    pub mode: &'static str,
    /// Header search passes in a row without a usable header decode, and
    /// how many start a sweep (0: never in headers mode).
    pub quiet_passes: u32,
    pub sweep_after: u32,
    /// The last confident data header decode heard while searching.
    pub last_decode: Option<LastDecode>,
}

pub struct Scanner {
    cfg: ScanCfg,
    sym_rate: f64,
    /// The full sweep.
    list: Vec<Hyp>,
    /// The header search: the probe MODCOD with its pilots, then flipped.
    probes: [Hyp; 2],
    pub mode: Mode,
    /// This pass heard a usable header decode: a hint was tried, or the
    /// decoder confirmed the loaded hypothesis.
    pass_heard: bool,
    /// Header search passes in a row without one.
    quiet: u32,
    /// Why the last sweep started: a misread hint (else quiet passes).
    pub sweep_misread: bool,
    /// The last confident data header decode, its run and when.
    last_decode: Option<(PlsDecode, u32, f64)>,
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
    /// Hints that did not lock in this round: tries without a confirming
    /// decode (the frame sync caught something else), or HINT_TRIES when
    /// the decoder confirmed it but its frames did not decode.
    failed_hints: Vec<(Hyp, u32)>,
    /// The last PLS detection was a code this receiver cannot decode.
    pub unsupported: Option<String>,
    /// The core receives 8PSK and short frames (2.1).
    psk8: bool,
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

/// The header search's probes: `h`, then `h` with the other pilots.
fn probes_for(h: Hyp) -> [Hyp; 2] {
    [h, Hyp { pilots: !h.pilots, ..h }]
}

impl Scanner {
    /// A scan starting now (`t`): load [`Scanner::current`]. `pls`: the
    /// core has the PLS decoder (used if `cfg.pls`).
    pub fn new(cfg: ScanCfg, sym_rate: f64, t: f64, pls: bool) -> Scanner {
        let pls = pls && cfg.pls;
        let list = Self::sweep_list(&cfg, false);
        let mode = if pls && cfg.sweep_after > 0 { Mode::Headers } else { Mode::Sweep };
        Scanner {
            cfg,
            sym_rate,
            current: list[0],
            found: list[0],
            probes: probes_for(list[0]),
            mode,
            pass_heard: false,
            quiet: 0,
            sweep_misread: false,
            last_decode: None,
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
            psk8: false,
            confirmed: None,
            lost_ref: t,
            load_fs: false,
            load_failed: 0,
            load_heard: false,
            in_place: 0,
            restarts: 0,
        }
    }

    /// MODCOD x pilots of the sweep (pilots off first for QPSK, on first for
    /// 8PSK: use pilots with 8PSK, docs/8psk_short_design.md 3.2).
    fn sweep_list(cfg: &ScanCfg, psk8: bool) -> Vec<Hyp> {
        cfg.modcods(psk8)
            .into_iter()
            .flat_map(|m| {
                let p = m.psk8();
                [Hyp { modcod: m, pilots: p }, Hyp { modcod: m, pilots: !p }]
            })
            .collect()
    }

    /// The core receives 8PSK and short frames (RX core 2.1): their PLS
    /// decodes are hints, and the 8PSK / short codes of `order` are swept.
    /// Call it right after [`Scanner::new`].
    pub fn with_8psk(mut self, psk8: bool) -> Scanner {
        self.psk8 = psk8;
        self.list = Self::sweep_list(&self.cfg, psk8);
        (self.current, self.found, self.probes) = (self.list[0], self.list[0], probes_for(self.list[0]));
        self
    }

    /// Whether the scan takes 8PSK and short frames.
    pub fn psk8(&self) -> bool {
        self.psk8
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
    /// code other than the current one that has not failed in this round.
    fn pls_detection(&mut self, d: PlsDecode, t: f64) -> Option<Hyp> {
        let Some(m) = d.receivable(self.psk8) else {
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
        self.pass_heard = true;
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
        (n * h.frame_s(self.sym_rate)).clamp(self.cfg.min_dwell_s, self.cfg.max_dwell_s)
    }

    /// Time without decoded frames after which a lock counts as lost.
    fn loss_s(&self) -> f64 {
        (4.0 * self.current.frame_s(self.sym_rate)).max(1.0)
    }

    /// Hypotheses per pass of the current mode.
    pub fn count(&self) -> usize {
        self.hyps().len()
    }

    fn hyps(&self) -> &[Hyp] {
        match self.mode {
            Mode::Headers => &self.probes,
            Mode::Sweep => &self.list,
        }
    }

    /// The mode a new search starts in.
    fn first_mode(&self) -> Mode {
        if self.pls && self.cfg.sweep_after > 0 {
            Mode::Headers
        } else {
            Mode::Sweep
        }
    }

    fn goto(&mut self, idx: usize, t: f64) -> Option<Hyp> {
        let mut idx = idx;
        if idx >= self.hyps().len() {
            self.pass += 1;
            idx = 0;
            match self.mode {
                Mode::Headers => {
                    // no hint, no confirmed probe: the decoder hears no
                    // header it can name (a weak signal, a false lock, a
                    // code it misreads as one this receiver cannot decode,
                    // a misread hint that did not decode): after
                    // sweep_after such passes try every code once
                    self.quiet = if self.pass_heard { 0 } else { self.quiet + 1 };
                    if self.quiet >= self.cfg.sweep_after {
                        self.quiet = 0;
                        self.mode = Mode::Sweep;
                        self.sweep_misread = false;
                    }
                }
                Mode::Sweep => {
                    self.failed_hints.clear();
                    self.mode = self.first_mode();
                }
            }
            self.pass_heard = false;
        }
        self.phase = Phase::Scanning { idx, since: t };
        self.consec_fail = 0;
        self.confirmed = None;
        let h = self.hyps()[idx];
        let changed = h != self.current;
        self.current = h;
        changed.then_some(h)
    }

    /// Feed an observation at time `t`; returns a hypothesis to load into
    /// the core (restart it) when that changes, or the loaded one to
    /// restart it in place.
    pub fn update(&mut self, t: f64, o: Obs) -> Option<Hyp> {
        if let Some((d, run)) = o.last {
            self.last_decode = Some((d, run, t));
        }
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
                // a hint while locked (the transmitter changed) resumes
                // with the header search on the found code
                self.probes = probes_for(self.current);
                self.mode = self.first_mode();
                (self.quiet, self.pass_heard) = (0, false);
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
            self.pass_heard |= matches!(self.phase, Phase::Scanning { .. });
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
                        // not decoding (a misread code): not in this round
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
                        // a misread code (confirmed, not decoding): the
                        // decoder will name it again; only trying the codes
                        // finds the transmitted one: the sweep, now
                        if self.confirmed.is_some() && self.mode == Mode::Headers {
                            self.mode = Mode::Sweep;
                            self.sweep_misread = true;
                            self.pass += 1;
                            (self.quiet, self.pass_heard) = (0, false);
                            return self.goto(0, t);
                        }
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
                if !o.fs_locked && t - self.last_ok >= self.current.frame_s(self.sym_rate)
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
                    self.probes = probes_for(found);
                    self.mode = self.first_mode();
                    (self.quiet, self.pass_heard) = (0, false);
                    self.pass = 1;
                    self.phase = Phase::Scanning { idx: 0, since: t };
                    self.consec_fail = 0;
                    self.current = self.hyps()[0];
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
                count: self.count(),
                pass: self.pass,
                modcod: self.current.modcod.name().to_string(),
                pilots: self.current.pilots,
                short: self.current.modcod.short(),
                dwell_s: self.dwell(self.current),
                elapsed_s: t - since,
                pls: self.pls,
                detected: self.hint.is_some(),
                unsupported: self.unsupported.clone(),
                mode: self.mode.name(),
                quiet_passes: self.quiet,
                sweep_after: if self.pls { self.cfg.sweep_after } else { 0 },
                last_decode: self.last_decode.map(|(d, run, at)| LastDecode {
                    modcod: d.name().to_string(),
                    pilots: d.pilots,
                    short: d.short,
                    supported: d.receivable(self.psk8).is_some(),
                    confident: d.confident,
                    run,
                    age_s: (t - at).max(0.0),
                }),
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
        let tf = truth.frame_s(sym_rate);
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
        for mc in Modcod::all().filter(|m| m.basic()) {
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
        run_pls_with(truth, code, sym_rate, cfg, limit, false)
    }

    /// [`run_pls`] on a core with (`psk8`: 2.1) or without 8PSK and short
    /// frames.
    fn run_pls_with(truth: Hyp, code: PlsDecode, sym_rate: f64, cfg: ScanCfg, limit: f64, psk8: bool) -> (f64, Scanner, u32) {
        let mut t = 0.0;
        let dt = 0.05;
        let mut s = Scanner::new(cfg, sym_rate, t, true).with_8psk(psk8);
        let mut loaded_at = 0.0;
        let tf = truth.frame_s(sym_rate);
        let acq = 3.0 * tf;
        let mut loads = 0;
        while t < limit {
            t += dt;
            let el = t - loaded_at;
            let pls = (s.current.pilots == truth.pilots && el > acq + s.pls_count() as f64 * tf).then_some(code);
            // a decode of the loaded code confirms it
            let pls_confirm = pls.is_some_and(|d| !d.differs(s.current.modcod, s.current.pilots));
            let o = if s.current == truth && el > acq {
                Obs { fs_locked: true, ok_frames: 1, failed_frames: 0, pls, pls_confirm, pls_decode: pls.is_some(), last: None }
            } else if el > acq {
                Obs {
                    fs_locked: true,
                    ok_frames: 0,
                    failed_frames: (dt / tf).ceil() as u32,
                    pls,
                    pls_confirm,
                    pls_decode: pls.is_some(),
                    last: None,
                }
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
        PlsDecode { modcod: h.modcod.modcod(), pilots: h.pilots, short: h.modcod.short(), confident: true, valid: true, ..Default::default() }
    }

    #[test]
    fn pls_finds_every_hypothesis_in_two_steps() {
        let cfg = ScanCfg::default();
        for mc in Modcod::all().filter(|m| m.basic()) {
            for pilots in [false, true] {
                let truth = Hyp { modcod: mc, pilots };
                let (t, s, loads) = run_pls(truth, code_of(truth), 1e6, cfg.clone(), 60.0);
                assert!(t.is_finite(), "{mc} pilots {pilots} not found");
                assert_eq!(s.current, truth);
                assert_eq!(s.count(), 2);
                // at most: pilots toggled once (the scan's second step), then the hint
                assert!(loads <= 2, "{mc} {pilots}: {loads} loads");
                let tf = frame_s(Modcod::DEFAULT, pilots, 1e6);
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
        let tf = frame_s(Modcod::DEFAULT, true, 1e6);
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
        assert_eq!(s.status(0.0).unwrap().count, 2);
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
        // not in this round any more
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

    /// A channel like the board's RX core with the PLS decoder, for lock
    /// time statistics: frame sync locks 3 frames after every load; with
    /// the transmitted pilots the decoder decodes every header (as `code`;
    /// `quiet`: none, a signal too weak for it) through the rule of
    /// `dvbs2-rx --detect`; each load with the transmitted pilots acquires
    /// falsely with probability `p_false` (frame sync locked, frames
    /// failing, no header: RX core 1.3 on a TS of null packets).
    struct Chan {
        truth: Hyp,
        code: PlsDecode,
        quiet: bool,
        p_false: f64,
        rng: u64,
    }

    impl Chan {
        fn rand(&mut self) -> f64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            (self.rng >> 11) as f64 / (1u64 << 53) as f64
        }

        /// Seconds to the lock (f64::INFINITY: none by `limit`), loads.
        fn run(&mut self, cfg: ScanCfg, sr: f64, pls: bool, limit: f64) -> (f64, u32, Scanner) {
            let mut s = Scanner::new(cfg, sr, 0.0, pls);
            let tf = self.truth.frame_s(sr);
            let (mut t, dt) = (0.0, 0.01);
            let (mut loaded_at, mut seen, mut loads) = (0.0, 0u64, 0u32);
            let mut bad = s.current.pilots == self.truth.pilots && self.rand() < self.p_false;
            let mut run = 0u32;
            while t < limit {
                t += dt;
                let n = ((t - loaded_at) / tf) as u64;
                let k = n.saturating_sub(seen.max(3)) as u32;
                seen = seen.max(n);
                let mut o = Obs { fs_locked: n >= 3, ..Default::default() };
                if k > 0 {
                    let right = s.current.pilots == self.truth.pilots && !bad;
                    if s.current == self.truth && !bad {
                        o.ok_frames = k;
                    } else {
                        o.failed_frames = k;
                    }
                    if pls && right && !self.quiet && n >= 4 {
                        let d = self.code;
                        run += k;
                        o.last = Some((d, run));
                        o.pls_decode = d.receivable(false).is_some();
                        o.pls_confirm = !d.differs(s.current.modcod, s.current.pilots);
                        // the --detect rule: another decodable code is a hint
                        // at once, an undecodable one after 2 x pls_count
                        o.pls = match d.receivable(false) {
                            Some(_) if o.pls_confirm => None,
                            Some(_) => Some(d),
                            None => (run >= 2 * s.pls_count()).then_some(d),
                        };
                    }
                }
                if s.update(t, o).is_some() {
                    loaded_at = t;
                    seen = 0;
                    loads += 1;
                    bad = s.current.pilots == self.truth.pilots && self.rand() < self.p_false;
                }
                if s.phase == Phase::Locked {
                    return (t, loads, s);
                }
            }
            (f64::INFINITY, loads, s)
        }
    }

    fn stats(v: &mut [f64]) -> (f64, f64, f64) {
        v.sort_by(f64::total_cmp);
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        (v[v.len() / 2], mean, v[v.len() - 1])
    }

    /// Lock times of every hypothesis, `seeds` runs each: the header search
    /// (default) against the full sweep (sweep_after 0, protocol <= 1.8).
    fn compare(sr: f64, quiet: bool, p_false: f64, code: Option<PlsDecode>, seeds: u64) -> [(f64, f64, f64); 2] {
        let mut out = [(0.0, 0.0, 0.0); 2];
        for (i, sweep_after) in [3, 0].into_iter().enumerate() {
            let mut v = Vec::new();
            for mc in Modcod::all().filter(|m| m.basic()) {
                for pilots in [false, true] {
                    let truth = Hyp { modcod: mc, pilots };
                    for seed in 0..seeds {
                        let mut c = Chan {
                            truth,
                            code: code.unwrap_or(code_of(truth)),
                            quiet,
                            p_false,
                            rng: 0x9E37_79B9_7F4A_7C15 ^ ((seed + 1) * 7919),
                        };
                        let (t, _, s) = c.run(ScanCfg { sweep_after, ..Default::default() }, sr, true, 300.0);
                        assert!(t.is_finite(), "{mc} pilots {pilots} sweep_after {sweep_after} seed {seed}: no lock");
                        assert_eq!(s.current, truth);
                        v.push(t);
                    }
                }
            }
            out[i] = stats(&mut v);
        }
        out
    }

    #[test]
    fn header_search_lock_times() {
        // every frame different (PRBS): no false acquisitions; a TS of null
        // packets: half the acquisitions with the right pilots go wrong
        for sr in [1e6, 333_333.3] {
            for (case, p_false) in [("prbs", 0.0), ("null packets", 0.5)] {
                let [new, old] = compare(sr, false, p_false, None, if p_false > 0.0 { 20 } else { 1 });
                eprintln!(
                    "{:.0} S/s {case}: header search median / mean / max {:.2} / {:.2} / {:.2} s, sweep {:.2} / {:.2} / {:.2} s",
                    sr, new.0, new.1, new.2, old.0, old.1, old.2
                );
                assert!(new.0 <= old.0 * 1.02 + 0.02 && new.1 <= old.1 * 1.02 + 0.02, "{sr} {case}: {new:?} vs {old:?}");
            }
        }
    }

    #[test]
    fn header_search_alternates_the_pilots() {
        // no signal the decoder hears: the probe (the first of the order)
        // with pilots off and on, sweep_after passes, then one sweep of all
        // 22, then the header search again
        let cfg = ScanCfg::default();
        let mut s = Scanner::new(cfg.clone(), 1e6, 0.0, true);
        let p = Hyp { modcod: m("qpsk2/3"), pilots: false };
        let st = s.status(0.0).unwrap();
        assert_eq!((st.mode, st.count, st.index, st.quiet_passes, st.sweep_after), ("headers", 2, 0, 0, 3));
        assert_eq!(s.current, p);
        let mut loads = Vec::new();
        let mut t = 0.0;
        while loads.len() < 5 + 22 + 2 {
            t += 0.01;
            if let Some(h) = s.update(t, Obs::default()) {
                loads.push((h, s.mode, s.status(t).unwrap().quiet_passes));
            }
        }
        let flip = Hyp { pilots: true, ..p };
        let want_headers = [(flip, 0), (p, 1), (flip, 1), (p, 2), (flip, 2)];
        for (k, (h, q)) in want_headers.iter().enumerate() {
            assert_eq!(loads[k], (*h, Mode::Headers, *q), "load {k}");
        }
        // the 3rd quiet pass: one sweep of all 22, from qpsk2/3 off
        assert_eq!(loads[5], (p, Mode::Sweep, 0));
        assert_eq!(loads[6], (flip, Mode::Sweep, 0));
        assert_eq!(loads[7].0, Hyp { modcod: m("qpsk3/4"), pilots: false });
        // dwell per step without decodes: the full dwell (no frame sync)
        let dw = s.dwell(p);
        assert!((t - (5.0 + 22.0 + 2.0) * dw).abs() < 30.0 * 0.011, "{t}");
        assert_eq!(loads[27].1, Mode::Headers, "back after one sweep");
        assert_eq!((loads[27].0, loads[28].0), (p, flip));
        // a pass with a hint or a confirmed probe is not quiet
        let mut s = Scanner::new(cfg.clone(), 1e6, 0.0, true);
        let mut t = 0.0;
        for _ in 0..40 {
            t += 0.1;
            s.update(t, Obs { pls_confirm: true, fs_locked: true, failed_frames: 1, ..Default::default() });
        }
        assert_eq!((s.mode, s.status(t).unwrap().quiet_passes), (Mode::Headers, 0));
        // sweep_after 0: the full sweep of protocol 1.8
        let s = Scanner::new(ScanCfg { sweep_after: 0, ..cfg.clone() }, 1e6, 0.0, true);
        let st = s.status(0.0).unwrap();
        assert_eq!((st.mode, st.count, st.pls), ("sweep", 22, true));
        // no PLS decoder: the sweep, sweep_after reported as 0
        let s = Scanner::new(cfg.clone(), 1e6, 0.0, false);
        let st = s.status(0.0).unwrap();
        assert_eq!((st.mode, st.count, st.sweep_after), ("sweep", 22, 0));
        assert!(ScanCfg { sweep_after: 101, ..cfg }.validate().is_err());
    }

    #[test]
    fn header_search_weak_signal_falls_back_to_the_sweep() {
        // frames decode but the PLS decoder hears no header: found by the
        // sweep after sweep_after quiet passes (6 probes more than the sweep)
        for sr in [1e6, 333_333.3] {
            let [new, old] = compare(sr, true, 0.0, None, 1);
            eprintln!(
                "{sr:.0} S/s, no header decoded: header search median / mean / max {:.2} / {:.2} / {:.2} s, sweep {:.2} / {:.2} / {:.2} s",
                new.0, new.1, new.2, old.0, old.1, old.2
            );
            let step = ScanCfg::default().max_dwell_s.min(11.0 * frame_s(Modcod::DEFAULT, true, sr)).max(0.3);
            assert!(new.2 <= old.2 + 6.0 * step + 0.1, "{new:?} {old:?}");
        }
    }

    #[test]
    fn header_search_misread_codes() {
        // the decoder misreads every header as qpsk3/5 pilots: the hint is
        // confirmed, its frames fail: the sweep at once
        let truth = Hyp { modcod: m("qpsk3/4"), pilots: true };
        let wrong = Hyp { modcod: m("qpsk3/5"), pilots: true };
        let mut c = Chan { truth, code: code_of(wrong), quiet: false, p_false: 0.0, rng: 1 };
        let (t, loads, s) = c.run(ScanCfg::default(), 1e6, true, 60.0);
        // (locked: the next search starts with the header search again)
        assert_eq!((s.current, s.mode, s.pass), (truth, Mode::Headers, 2));
        // probe off, probe on, the hint (3 dwells), the sweep's 4th step
        assert!(t < 8.0 * s.dwell(truth), "{t} s, {loads} loads");
        // ... as an 8PSK code (not tried, reported): the sweep after 3 quiet passes
        let d8 = PlsDecode { modcod: 13, pilots: true, confident: true, valid: true, ..Default::default() };
        let mut c = Chan { truth, code: d8, quiet: false, p_false: 0.0, rng: 1 };
        let (t, _, s) = c.run(ScanCfg::default(), 1e6, true, 60.0);
        assert_eq!((s.current, s.unsupported.as_deref()), (truth, Some("8psk2/3")));
        assert!(t < 12.0 * s.dwell(truth), "{t} s");
        // the status shows the last decode
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true);
        s.update(0.1, Obs { last: Some((d8, 4)), ..Default::default() });
        let ld = s.status(0.35).unwrap().last_decode.unwrap();
        assert_eq!((ld.modcod.as_str(), ld.pilots, ld.supported, ld.run), ("8psk2/3", true, false, 4));
        assert!((ld.age_s - 0.25).abs() < 1e-9);
    }

    #[test]
    fn header_search_probes_the_found_code() {
        // locked on qpsk9/10 pilots, lost for relock_s: the header search
        // starts on qpsk9/10 pilots, then without
        let found = Hyp { modcod: m("qpsk9/10"), pilots: true };
        let mut c = Chan { truth: found, code: code_of(found), quiet: false, p_false: 0.0, rng: 1 };
        let (t, _, mut s) = c.run(ScanCfg::default(), 1e6, true, 60.0);
        assert_eq!((s.phase, s.current), (Phase::Locked, found));
        s.update(t + 1.1, Obs::default());
        assert!(matches!(s.phase, Phase::Lost { .. }));
        let mut tt = t + 1.1;
        while matches!(s.phase, Phase::Lost { .. }) {
            tt += 0.05;
            s.update(tt, Obs::default());
        }
        assert_eq!((s.mode, s.count(), s.current), (Mode::Headers, 2, found));
        let mut r = None;
        while r.is_none() {
            tt += 0.05;
            r = s.update(tt, Obs::default());
        }
        assert_eq!(r, Some(Hyp { pilots: false, ..found }));
    }

    #[test]
    fn order() {
        let c = ScanCfg { order: vec!["qpsk9/10".into(), "1/4".into()], ..Default::default() };
        let v = c.modcods(true);
        assert_eq!(v.len(), 11);
        assert_eq!(v[0], m("qpsk9/10"));
        assert_eq!(v[1], m("qpsk1/4"));
        assert!(ScanCfg { order: vec!["x".into()], ..Default::default() }.validate().is_err());
        // 8PSK and short codes: swept when listed and the core has them
        let c = ScanCfg { order: vec!["8psk2/3".into(), "qpsk1/2 short".into(), "qpsk2/3".into()], ..Default::default() };
        assert!(c.validate().is_ok());
        assert_eq!(c.modcods(true)[..3], [m("8psk2/3"), m("qpsk1/2 short"), m("qpsk2/3")]);
        assert_eq!(c.modcods(true).len(), 13);
        assert_eq!(c.modcods(false)[0], m("qpsk2/3"));
        assert_eq!(c.modcods(false).len(), 11);
        let s = Scanner::new(c.clone(), 1e6, 0.0, false).with_8psk(true);
        assert_eq!((s.count(), s.current), (26, Hyp { modcod: m("8psk2/3"), pilots: true }), "8PSK: pilots on first");
        assert_eq!(Scanner::new(c, 1e6, 0.0, false).count(), 22);
        assert!(ScanCfg { order: vec!["qpsk9/10 short".into()], ..Default::default() }.validate().is_err());
    }

    #[test]
    fn psk8_and_short_by_hints() {
        // RX core 2.1: an 8PSK or short-frame signal names itself to the
        // QPSK probes (the decoder decodes its headers with the right
        // pilots) and is tried at once: found in the probes' steps
        let codes = ["8psk2/3", "8psk9/10", "8psk3/5 short", "8psk8/9 short", "qpsk1/4 short", "qpsk8/9 short"];
        for (c, pilots) in codes.iter().flat_map(|c| [(*c, false), (*c, true)]) {
            let truth = Hyp { modcod: m(c), pilots };
            let (t, s, loads) = run_pls_with(truth, code_of(truth), 1e6, ScanCfg::default(), 30.0, true);
            assert!(t.is_finite() && s.current == truth, "{truth}: {t}");
            assert!(loads <= 2 && t < 1.5, "{truth}: {loads} loads, {t} s");
            assert_eq!(s.status(t), None);
            // an older core: reported, never tried
            let (t, s, _) = run_pls_with(truth, code_of(truth), 1e6, ScanCfg::default(), 20.0, false);
            assert!(t.is_infinite(), "{truth}");
            assert_eq!(s.unsupported, Some(format!("{}{}", truth.modcod.name(), if truth.modcod.short() { " short" } else { "" })));
        }
        // ... while QPSK takes the same steps and time on either core
        for mc in Modcod::all().filter(|m| m.basic()) {
            for pilots in [false, true] {
                let truth = Hyp { modcod: mc, pilots };
                let a = run_pls_with(truth, code_of(truth), 333e3, ScanCfg::default(), 60.0, false);
                let b = run_pls_with(truth, code_of(truth), 333e3, ScanCfg::default(), 60.0, true);
                assert_eq!((a.0, a.2, a.1.current), (b.0, b.2, b.1.current), "{truth}");
            }
        }
        // a hint's status names the frame size; the last decode is supported
        let mut s = Scanner::new(ScanCfg::default(), 1e6, 0.0, true).with_8psk(true);
        let h = Hyp { modcod: m("8psk2/3 short"), pilots: true };
        let d = code_of(h);
        assert_eq!(s.update(0.1, Obs { pls: Some(d), last: Some((d, 1)), ..Default::default() }), Some(h));
        let st = s.status(0.2).unwrap();
        assert_eq!((st.modcod.as_str(), st.short, st.pilots, st.detected), ("8psk2/3", true, true, true));
        assert!(st.last_decode.unwrap().supported);
        assert_eq!(h.to_string(), "8psk2/3 pilots short");
        // the dwell follows the code's (shorter) frame
        let s = Scanner::new(ScanCfg { min_dwell_s: 0.0, ..Default::default() }, 333e3, 0.0, false);
        assert!((s.dwell(h) - 8.0 * 5598.0 / 333e3).abs() < 1e-12);
    }
}
