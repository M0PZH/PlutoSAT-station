//! Narrowband modulation on the ARM, the transmit counterpart of
//! [`crate::nbdemod`]: 12 kHz audio or keying to 12 kHz complex baseband,
//! level and peak limiting, then interpolation to the 48 kHz complex IQ
//! the PL iqtx core reads from DDR.
//!
//! ```text
//!  SSB:  12 kHz audio ─[gain]─[compressor | clip]─[pre-mix −fc]─ LPF (real taps, I and Q) ─[post-mix +fc]─┐
//!  CW:   keyer envelope (raised-cosine edges) ──────────────────────────────── carrier at 0 Hz ───────────┤
//!  tones: one or two complex exponentials ────────────────────────────────────────────────────────────────┤
//!  FT8 / FT4: GFSK phase (plutosatd, plutosat-ft8's PhaseGen) ─────────────────────────────────────────────┤
//!                                                                                                          │
//!   ┌──────────────────────────────────────────────────────────────────────────────────────────────────────┘
//!   └─ x level ─ look-ahead limiter ─ HB ↑2 ─ HB ↑2 ─ 48 kHz complex ─ int16 I/Q
//! ```
//!
//! Baseband 0 Hz is the dial frequency: USB occupies +low .. +high, LSB
//! −high .. −low, a CW carrier sits at 0 Hz, FT8 / FT4 at +audio offset.
//!
//! The sideband filter is a *Weaver* modulator: the real audio is moved
//! down by the passband centre fc (its positive-frequency half to DC, the
//! negative half to −2 fc), a symmetric real low-pass of half the
//! passband width keeps only the first, and the result is moved back up
//! by fc (USB) — or the mirror image for LSB. The opposite sideband sits
//! at least 2 fc − half away from DC in the filter and is rejected by its
//! stopband (65 dB, Kaiser); the measured suppression is in the tests.
//!
//! The half-band interpolators (70 dB) keep everything up to 3 kHz; their
//! images (at 12 kHz ± f and 24 kHz ± f) are below −70 dB.

use crate::nbdemod::{halfband, kaiser_len, lowpass, Agc, AgcConfig, HbInterp, Nco, SymFir, C32, HB_ATTEN, LPF_ATTEN};
use std::collections::VecDeque;
use std::f64::consts::PI;

/// Baseband (audio) rate.
pub const FS_BB: f64 = 12000.0;
/// Output rate (the iqtx core's input).
pub const FS_TX: f64 = 48000.0;
/// Highest audio / baseband frequency the chain carries.
pub const AUDIO_MAX_HZ: f64 = 3000.0;

/// An error of a modulator set-up.
#[derive(Debug, Clone, PartialEq)]
pub struct ModError(pub String);

impl std::fmt::Display for ModError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModError {}

// ------------------------------------------------------------------ SSB

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sideband {
    Usb,
    Lsb,
}

/// SSB modulator settings.
#[derive(Debug, Clone, PartialEq)]
pub struct SsbConfig {
    pub sideband: Sideband,
    /// Audio passband edges (−6 dB), Hz.
    pub low_hz: f64,
    pub high_hz: f64,
    /// Microphone gain, dB.
    pub mic_gain_db: f32,
    /// Speech compression: the most the compressor raises quiet speech,
    /// dB (0: off, the audio is only clipped at full scale).
    pub compress_db: f32,
}

impl Default for SsbConfig {
    fn default() -> Self {
        SsbConfig { sideband: Sideband::Usb, low_hz: 300.0, high_hz: 2700.0, mic_gain_db: 0.0, compress_db: 0.0 }
    }
}

impl SsbConfig {
    pub fn validate(&self) -> Result<(), ModError> {
        let (lo, hi) = (self.low_hz, self.high_hz);
        if !(100.0..=1000.0).contains(&lo) || !(hi <= AUDIO_MAX_HZ && hi >= lo + 500.0) {
            return Err(ModError(format!("SSB passband {lo:.0} .. {hi:.0} Hz (low 100 .. 1000, high <= {AUDIO_MAX_HZ:.0}, at least 500 Hz wide)")));
        }
        if !(-30.0..=40.0).contains(&self.mic_gain_db) {
            return Err(ModError(format!("mic gain {} dB outside -30 .. 40", self.mic_gain_db)));
        }
        if !(0.0..=24.0).contains(&self.compress_db) {
            return Err(ModError(format!("compression {} dB outside 0 .. 24", self.compress_db)));
        }
        Ok(())
    }
}

/// Weaver SSB modulator: 12 kHz real audio (full scale 1.0) to 12 kHz
/// complex baseband (a full-scale tone in the passband gives |x| = 1).
pub struct SsbMod {
    cfg: SsbConfig,
    gain: f32,
    comp: Option<Agc>,
    pre: Nco,
    lpf: SymFir,
    post: Nco,
    taps: usize,
    peak_in: f32,
    buf: Vec<C32>,
}

/// Compressor target level (−6 dBFS) before the clipper.
const COMP_TARGET: f32 = 0.5;

impl SsbMod {
    pub fn new(cfg: SsbConfig) -> Result<SsbMod, ModError> {
        cfg.validate()?;
        let (lo, hi) = (cfg.low_hz, cfg.high_hz);
        let tw = (2.0 * lo).min(300.0);
        let half = (hi - lo) / 2.0;
        let fc = (lo + hi) / 2.0;
        let n = kaiser_len(LPF_ATTEN, tw / FS_BB) | 1;
        let taps = lowpass(n, half / FS_BB, LPF_ATTEN);
        let s = if cfg.sideband == Sideband::Usb { 1.0 } else { -1.0 };
        let comp = (cfg.compress_db > 0.0).then(|| {
            Agc::new(
                &AgcConfig { enabled: true, target: COMP_TARGET, attack_ms: 2.0, hang_ms: 50.0, decay_ms: 300.0, max_gain_db: cfg.compress_db, manual_gain_db: 0.0 },
                FS_BB,
            )
        });
        Ok(SsbMod {
            gain: 10f32.powf(cfg.mic_gain_db / 20.0),
            comp,
            pre: Nco::new(-s * fc, FS_BB),
            lpf: SymFir::new(&taps),
            post: Nco::new(s * fc, FS_BB),
            taps: n,
            peak_in: 0.0,
            buf: Vec::new(),
            cfg,
        })
    }

    pub fn config(&self) -> &SsbConfig {
        &self.cfg
    }

    /// Length of the sideband filter.
    pub fn taps(&self) -> usize {
        self.taps
    }

    /// Delay of the filter (and the compressor's look-ahead), ms.
    pub fn delay_ms(&self) -> f64 {
        (self.taps - 1) as f64 / 2.0 / FS_BB * 1e3 + if self.comp.is_some() { 2.0 } else { 0.0 }
    }

    /// The largest |input| x gain since the last call (the mic meter;
    /// above 1.0 the audio is clipped).
    pub fn take_peak(&mut self) -> f32 {
        std::mem::replace(&mut self.peak_in, 0.0)
    }

    /// Current compressor gain, dB (0 without compression).
    pub fn compress_gain_db(&self) -> f32 {
        self.comp.as_ref().map(|c| c.gain_db()).unwrap_or(0.0)
    }

    /// Modulate `audio` (12 kHz) and append as many baseband samples.
    pub fn process(&mut self, audio: &[f32], out: &mut Vec<C32>) {
        let mut b = std::mem::take(&mut self.buf);
        b.clear();
        let mut peak = self.peak_in;
        for &a in audio {
            let x = a * self.gain;
            peak = peak.max(x.abs());
            let y = match self.comp.as_mut() {
                // the AGC levels speech at -6 dBFS (raising it at most
                // compress_db); the soft clipper takes the overshoots
                Some(c) => soft_clip(c.step(x) / COMP_TARGET * 0.7),
                None => x.clamp(-1.0, 1.0),
            };
            // x 2: the kept half of a real tone has half its amplitude
            b.push([2.0 * y, 0.0]);
        }
        self.peak_in = peak;
        self.pre.mix(&mut b);
        let start = out.len();
        self.lpf.process(&b, out);
        self.post.mix(&mut out[start..]);
        self.buf = b;
    }
}

/// Soft clipper: linear to 0.5, then smoothly to +-1.
#[inline]
fn soft_clip(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.5 {
        x
    } else {
        let y = 0.5 + 0.5 * ((a - 0.5) / 0.5).tanh();
        y.copysign(x)
    }
}

// ------------------------------------------------------------------ CW

/// Morse code of a character (letters, digits, punctuation).
pub fn morse(c: char) -> Option<&'static str> {
    Some(match c.to_ascii_uppercase() {
        'A' => ".-",
        'B' => "-...",
        'C' => "-.-.",
        'D' => "-..",
        'E' => ".",
        'F' => "..-.",
        'G' => "--.",
        'H' => "....",
        'I' => "..",
        'J' => ".---",
        'K' => "-.-",
        'L' => ".-..",
        'M' => "--",
        'N' => "-.",
        'O' => "---",
        'P' => ".--.",
        'Q' => "--.-",
        'R' => ".-.",
        'S' => "...",
        'T' => "-",
        'U' => "..-",
        'V' => "...-",
        'W' => ".--",
        'X' => "-..-",
        'Y' => "-.--",
        'Z' => "--..",
        '0' => "-----",
        '1' => ".----",
        '2' => "..---",
        '3' => "...--",
        '4' => "....-",
        '5' => ".....",
        '6' => "-....",
        '7' => "--...",
        '8' => "---..",
        '9' => "----.",
        '.' => ".-.-.-",
        ',' => "--..--",
        '?' => "..--..",
        '/' => "-..-.",
        '=' => "-...-",
        '+' => ".-.-.",
        '-' => "-....-",
        '\'' => ".----.",
        '(' => "-.--.",
        ')' => "-.--.-",
        ':' => "---...",
        ';' => "-.-.-.",
        '@' => ".--.-.",
        '"' => ".-..-.",
        '!' => "-.-.--",
        '&' => ".-...",
        _ => return None,
    })
}

/// One unit of the keyer's queue: a character, a word space, or a
/// prosign (`<AR>`: the codes of its letters run together).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CwToken {
    Char(char),
    Space,
    Prosign(String),
}

impl CwToken {
    fn text(&self) -> String {
        match self {
            CwToken::Char(c) => c.to_string(),
            CwToken::Space => " ".into(),
            CwToken::Prosign(p) => format!("<{p}>"),
        }
    }

    fn code(&self) -> Option<String> {
        match self {
            CwToken::Char(c) => morse(*c).map(str::to_string),
            CwToken::Space => None,
            CwToken::Prosign(p) => {
                let codes: Option<Vec<&str>> = p.chars().map(morse).collect();
                codes.map(|v| v.concat())
            }
        }
    }
}

/// Parse text for the keyer: letters, digits and the punctuation of
/// [`morse`], runs of white space as one word space, `<SK>` style
/// prosigns. Other characters are dropped (returned as the second item).
pub fn cw_tokens(text: &str) -> (Vec<CwToken>, usize) {
    let mut v = Vec::new();
    let mut dropped = 0;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c.is_whitespace() {
            if v.last() != Some(&CwToken::Space) {
                v.push(CwToken::Space);
            }
        } else if c == '<' {
            let mut p = String::new();
            let mut closed = false;
            for d in it.by_ref() {
                if d == '>' {
                    closed = true;
                    break;
                }
                p.push(d.to_ascii_uppercase());
            }
            if closed && !p.is_empty() && p.chars().all(|c| morse(c).is_some()) {
                v.push(CwToken::Prosign(p));
            } else {
                dropped += p.chars().count() + 1 + closed as usize;
            }
        } else if morse(c).is_some() {
            v.push(CwToken::Char(c.to_ascii_uppercase()));
        } else {
            dropped += 1;
        }
    }
    (v, dropped)
}

/// The CW keyer: a type-ahead queue sent at `wpm` (PARIS: a dit is 1.2 /
/// wpm s), element 1 / 3 dits, gaps 1 / 3 / 7 dits, with raised-cosine
/// edges of `rise_ms` (10 .. 90 % in about 0.6 rise_ms; the element keeps
/// its length between the 50 % points). Output: the envelope 0 .. 1 at
/// 12 kHz.
pub struct CwKeyer {
    fs: f64,
    unit: usize,
    rise: usize,
    queue: VecDeque<CwToken>,
    /// Key states of the token being sent (on?, samples).
    elems: VecDeque<(bool, usize)>,
    left: usize,
    keyed: bool,
    ramp: usize,
    /// Text sent (recent), the token being sent.
    sent: String,
    current: Option<CwToken>,
    sent_total: u64,
}

/// Bound of the type-ahead queue, tokens.
pub const CW_QUEUE_MAX: usize = 4096;

impl CwKeyer {
    pub fn new(wpm: f64, rise_ms: f64, fs: f64) -> Result<CwKeyer, ModError> {
        let mut k = CwKeyer {
            fs,
            unit: 1,
            rise: 1,
            queue: VecDeque::new(),
            elems: VecDeque::new(),
            left: 0,
            keyed: false,
            ramp: 0,
            sent: String::new(),
            current: None,
            sent_total: 0,
        };
        k.set_speed(wpm, rise_ms)?;
        Ok(k)
    }

    /// Speed and edge time (applied from the next element).
    pub fn set_speed(&mut self, wpm: f64, rise_ms: f64) -> Result<(), ModError> {
        if !(5.0..=60.0).contains(&wpm) {
            return Err(ModError(format!("CW speed {wpm} WPM outside 5 .. 60")));
        }
        if !(1.0..=15.0).contains(&rise_ms) {
            return Err(ModError(format!("CW edge {rise_ms} ms outside 1 .. 15")));
        }
        let unit = (1.2 / wpm * self.fs).round() as usize;
        let rise = (rise_ms * 1e-3 * self.fs).round().max(1.0) as usize;
        if rise > unit {
            return Err(ModError(format!("CW edge {rise_ms} ms longer than a dit at {wpm} WPM")));
        }
        self.unit = unit;
        self.rise = rise;
        Ok(())
    }

    /// Queue text; returns (tokens queued, characters dropped). The queue
    /// is bounded ([`CW_QUEUE_MAX`]): what does not fit is dropped.
    pub fn push_text(&mut self, text: &str) -> (usize, usize) {
        let (toks, mut dropped) = cw_tokens(text);
        let mut n = 0;
        for t in toks {
            if self.queue.len() >= CW_QUEUE_MAX {
                dropped += 1;
                continue;
            }
            // no leading space on an idle keyer, no double spaces
            if t == CwToken::Space && (self.queue.back() == Some(&CwToken::Space) || (self.queue.is_empty() && self.current.is_none())) {
                continue;
            }
            self.queue.push_back(t);
            n += 1;
        }
        (n, dropped)
    }

    /// Drop the queue and stop at once (the element being sent ends with
    /// its falling edge).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.elems.clear();
        self.left = 0;
        self.keyed = false;
        self.current = None;
    }

    /// Nothing queued, nothing being sent, the envelope at 0.
    pub fn idle(&self) -> bool {
        self.queue.is_empty() && self.elems.is_empty() && self.left == 0 && self.ramp == 0
    }

    /// The key is down (an element is being sent).
    pub fn keyed(&self) -> bool {
        self.keyed || self.ramp > 0
    }

    /// The queued text not yet started.
    pub fn pending(&self) -> String {
        self.queue.iter().map(CwToken::text).collect()
    }

    /// The token being sent.
    pub fn current(&self) -> Option<String> {
        self.current.as_ref().map(CwToken::text)
    }

    /// The last 64 characters sent (or started), and the total count.
    pub fn sent(&self) -> (&str, u64) {
        (&self.sent, self.sent_total)
    }

    /// Seconds of keying the queue still holds (estimate at the current speed).
    pub fn pending_s(&self) -> f64 {
        let dits: usize = self
            .queue
            .iter()
            .map(|t| match t.code() {
                None => 4,
                Some(c) => c.chars().map(|e| if e == '-' { 4 } else { 2 }).sum::<usize>() + 2,
            })
            .sum();
        (dits * self.unit + self.left + self.elems.iter().map(|e| e.1).sum::<usize>()) as f64 / self.fs
    }

    fn next_token(&mut self) {
        let Some(t) = self.queue.pop_front() else {
            self.current = None;
            return;
        };
        let u = self.unit;
        match t.code() {
            // a word space: 7 units after a character = its 3 + 4
            None => self.elems.push_back((false, 4 * u)),
            Some(code) => {
                for e in code.chars() {
                    self.elems.push_back((true, if e == '-' { 3 * u } else { u }));
                    self.elems.push_back((false, u));
                }
                // letter space: 3 units
                if let Some(last) = self.elems.back_mut() {
                    last.1 += 2 * u;
                }
            }
        }
        self.sent.push_str(&t.text());
        self.sent_total += 1;
        if self.sent.len() > 64 {
            let cut = self.sent.len() - 64;
            let cut = (cut..self.sent.len()).find(|&i| self.sent.is_char_boundary(i)).unwrap_or(0);
            self.sent.drain(..cut);
        }
        self.current = Some(t);
    }

    /// Append `n` envelope samples.
    pub fn process(&mut self, n: usize, out: &mut Vec<f32>) {
        for _ in 0..n {
            while self.left == 0 {
                if let Some((on, len)) = self.elems.pop_front() {
                    self.keyed = on;
                    self.left = len;
                } else {
                    self.keyed = false;
                    self.next_token();
                    if self.elems.is_empty() {
                        break;
                    }
                }
            }
            if self.left > 0 {
                self.left -= 1;
            }
            if self.keyed {
                self.ramp = (self.ramp + 1).min(self.rise);
            } else {
                self.ramp = self.ramp.saturating_sub(1);
            }
            out.push(rc_edge(self.ramp, self.rise));
        }
    }
}

/// Raised-cosine edge value at position `k` of `n`.
#[inline]
fn rc_edge(k: usize, n: usize) -> f32 {
    if k >= n {
        1.0
    } else {
        (0.5 - 0.5 * (PI * k as f64 / n as f64).cos()) as f32
    }
}

// ------------------------------------------------------------------ tones

/// One or two steady tones at baseband (Hz, positive: above the dial),
/// total peak amplitude 1 (two tones: 0.5 each, the PEP of the pair is
/// full scale and the mean power 6 dB below it, the classic two-tone test).
pub struct ToneGen {
    ncos: Vec<Nco>,
    amp: f32,
}

impl ToneGen {
    pub fn new(freqs: &[f64]) -> Result<ToneGen, ModError> {
        if freqs.is_empty() || freqs.len() > 2 {
            return Err(ModError("one or two tones".into()));
        }
        for f in freqs {
            if !(-AUDIO_MAX_HZ..=AUDIO_MAX_HZ).contains(f) {
                return Err(ModError(format!("tone {f} Hz outside +-{AUDIO_MAX_HZ:.0}")));
            }
        }
        Ok(ToneGen { ncos: freqs.iter().map(|&f| Nco::new(f, FS_BB)).collect(), amp: 1.0 / freqs.len() as f32 })
    }

    pub fn process(&mut self, n: usize, out: &mut Vec<C32>) {
        let start = out.len();
        out.resize(start + n, [0.0; 2]);
        let mut t = vec![[self.amp, 0.0f32]; n];
        for nco in self.ncos.iter_mut() {
            for v in t.iter_mut() {
                *v = [self.amp, 0.0];
            }
            nco.mix(&mut t);
            for (o, v) in out[start..].iter_mut().zip(&t) {
                o[0] += v[0];
                o[1] += v[1];
            }
        }
    }
}

// ------------------------------------------------------------------ output

/// Look-ahead peak limiter on complex baseband: the output never exceeds
/// |x| = 1. The gain falls along a raised-cosine over the look-ahead
/// (2 ms) before a peak arrives and recovers with `release_ms`. Speech
/// that is already clipped (SSB) and the constant-envelope modes stay
/// below 1 and pass untouched.
pub struct Limiter {
    look: usize,
    delay: VecDeque<C32>,
    mags: VecDeque<f32>,
    gain: f32,
    /// gain ramp: from, to, step
    ramp: Option<(f32, f32, usize)>,
    k_rel: f32,
    min_gain: f32,
}

impl Limiter {
    pub fn new(fs: f64, look_ms: f64, release_ms: f64) -> Limiter {
        let look = ((look_ms * 1e-3 * fs).round() as usize).max(1);
        Limiter {
            look,
            delay: VecDeque::from(vec![[0.0; 2]; look]),
            mags: VecDeque::from(vec![0.0; look]),
            gain: 1.0,
            ramp: None,
            k_rel: (1.0 - (-1.0 / (release_ms * 1e-3 * fs)).exp()) as f32,
            min_gain: 1.0,
        }
    }

    /// The smallest gain since the last call, dB (0: not limiting).
    pub fn take_reduction_db(&mut self) -> f32 {
        let g = std::mem::replace(&mut self.min_gain, self.gain);
        -20.0 * g.max(1e-6).log10()
    }

    /// Delay, samples.
    pub fn delay(&self) -> usize {
        self.look
    }

    pub fn process(&mut self, x: &mut [C32]) {
        for v in x.iter_mut() {
            let m = (v[0] * v[0] + v[1] * v[1]).sqrt();
            self.delay.push_back(*v);
            self.mags.push_back(m);
            // peak of the window ahead (the samples that will be output
            // during the next `look` steps)
            let peak = self.mags.iter().fold(0.0f32, |a, &b| a.max(b));
            let want = if peak > 1.0 { 1.0 / peak } else { 1.0 };
            match self.ramp {
                Some((_, to, _)) if want >= to => {}
                _ if want < self.gain => {
                    // fall to `want` over the look-ahead
                    self.ramp = Some((self.gain, want, 0));
                }
                _ => {}
            }
            if let Some((from, to, k)) = self.ramp {
                let k = k + 1;
                self.gain = from + (to - from) * rc_edge(k, self.look);
                self.ramp = if k >= self.look { None } else { Some((from, to, k)) };
            } else if self.gain < want {
                self.gain += self.k_rel * (want - self.gain);
            }
            self.min_gain = self.min_gain.min(self.gain);
            let d = self.delay.pop_front().unwrap();
            self.mags.pop_front();
            *v = [d[0] * self.gain, d[1] * self.gain];
        }
    }
}

/// 12 kHz -> 48 kHz complex interpolator: two 70 dB half-band stages that
/// keep +-3 kHz (gain 1).
pub struct Upsampler {
    hb1: HbInterp,
    hb2: HbInterp,
    taps: (usize, usize),
    mid: Vec<C32>,
}

impl Default for Upsampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Upsampler {
    pub fn new() -> Upsampler {
        let h1 = halfband(AUDIO_MAX_HZ / (2.0 * FS_BB), HB_ATTEN);
        let h2 = halfband(AUDIO_MAX_HZ / (4.0 * FS_BB), HB_ATTEN);
        Upsampler { taps: (4 * h1.len() - 1, 4 * h2.len() - 1), hb1: HbInterp::new(h1), hb2: HbInterp::new(h2), mid: Vec::new() }
    }

    /// Group delay, in output samples.
    pub fn delay(&self) -> f64 {
        (self.taps.0 - 1) as f64 / 2.0 * 2.0 + (self.taps.1 - 1) as f64 / 2.0
    }

    /// Append 4 output samples per input sample.
    pub fn process(&mut self, inp: &[C32], out: &mut Vec<C32>) {
        let mut m = std::mem::take(&mut self.mid);
        m.clear();
        self.hb1.process(inp, &mut m);
        self.hb2.process(&m, out);
        self.mid = m;
    }
}

/// Complex samples (full scale 1.0) to interleaved int16 I, Q at
/// amplitude `scale` (<= 1.0); returns the peak |x| x scale.
pub fn to_iq16(x: &[C32], scale: f32, out: &mut Vec<i16>) -> f32 {
    let mut peak = 0.0f32;
    let s = scale * 32767.0;
    for v in x {
        let (i, q) = (v[0] * s, v[1] * s);
        peak = peak.max(i * i + q * q);
        out.push(i.round().clamp(-32767.0, 32767.0) as i16);
        out.push(q.round().clamp(-32767.0, 32767.0) as i16);
    }
    peak.sqrt() / 32767.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Power of x at frequency f (Hz) at rate fs, Hann-windowed DFT bin,
    /// normalised so a unit complex tone gives 0 dB.
    fn power_db(x: &[C32], f: f64, fs: f64) -> f64 {
        let n = x.len();
        let (mut re, mut im, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
        for (k, v) in x.iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * PI * k as f64 / n as f64).cos();
            let p = -2.0 * PI * f * k as f64 / fs;
            let (c, s) = (p.cos(), p.sin());
            re += w * (v[0] as f64 * c - v[1] as f64 * s);
            im += w * (v[0] as f64 * s + v[1] as f64 * c);
            wsum += w;
        }
        10.0 * ((re * re + im * im) / (wsum * wsum)).max(1e-30).log10()
    }

    /// Hann-windowed power spectrum (radix-2 FFT of the first 2^k
    /// samples), normalised so that a unit complex tone on a bin is 0 dB:
    /// (frequency, dB) for every bin, -fs/2 .. fs/2.
    fn spectrum(x: &[C32], fs: f64) -> Vec<(f64, f64)> {
        let n = 1usize << (usize::BITS - 1 - x.len().leading_zeros());
        let mut re: Vec<f64> = Vec::with_capacity(n);
        let mut im: Vec<f64> = Vec::with_capacity(n);
        let mut wsum = 0.0;
        for (k, v) in x[..n].iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * PI * k as f64 / n as f64).cos();
            wsum += w;
            re.push(w * v[0] as f64);
            im.push(w * v[1] as f64);
        }
        // bit reversal, then butterflies
        let mut j = 0;
        for i in 1..n {
            let mut b = n >> 1;
            while j & b != 0 {
                j ^= b;
                b >>= 1;
            }
            j |= b;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let a = -2.0 * PI / len as f64;
            for s in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (c, si) = ((a * k as f64).cos(), (a * k as f64).sin());
                    let (p, q) = (s + k, s + k + len / 2);
                    let tr = re[q] * c - im[q] * si;
                    let ti = re[q] * si + im[q] * c;
                    re[q] = re[p] - tr;
                    im[q] = im[p] - ti;
                    re[p] += tr;
                    im[p] += ti;
                }
            }
            len <<= 1;
        }
        (0..n)
            .map(|k| {
                let kk = (k + n / 2) % n;
                let f = (kk as f64 - if kk >= n / 2 { n as f64 } else { 0.0 }) * fs / n as f64;
                (f, 10.0 * ((re[kk] * re[kk] + im[kk] * im[kk]) / (wsum * wsum)).max(1e-30).log10())
            })
            .collect()
    }

    /// The largest bin within [f0, f1] (scalloping: up to 1.4 dB low).
    fn max_db(x: &[C32], f0: f64, f1: f64, fs: f64) -> f64 {
        spectrum(x, fs).into_iter().filter(|(f, _)| *f >= f0 && *f <= f1).map(|p| p.1).fold(f64::MIN, f64::max)
    }

    fn tone(f: f64, amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|k| amp * (2.0 * PI * f * k as f64 / FS_BB).cos() as f32).collect()
    }

    /// SSB of a real tone through the whole chain, the steady part at 48 kHz.
    fn ssb_48k(sb: Sideband, f: &[f64]) -> Vec<C32> {
        let mut m = SsbMod::new(SsbConfig { sideband: sb, ..Default::default() }).unwrap();
        let n = 24000;
        let mut a = vec![0.0f32; n];
        for &fi in f {
            for (x, t) in a.iter_mut().zip(tone(fi, 0.5 / f.len() as f32, n)) {
                *x += t;
            }
        }
        let mut bb = Vec::new();
        m.process(&a, &mut bb);
        let mut up = Upsampler::new();
        let mut o = Vec::new();
        up.process(&bb, &mut o);
        o.split_off(o.len() / 2)
    }

    #[test]
    fn ssb_opposite_sideband_suppression() {
        for f in [400.0, 1000.0, 1700.0, 2500.0] {
            for sb in [Sideband::Usb, Sideband::Lsb] {
                let o = ssb_48k(sb, &[f]);
                let s = if sb == Sideband::Usb { 1.0 } else { -1.0 };
                let want = power_db(&o, s * f, FS_TX);
                let image = power_db(&o, -s * f, FS_TX);
                assert!((want - -6.0).abs() < 0.5, "{sb:?} {f} Hz: wanted {want:.1} dB");
                assert!(want - image >= 60.0, "{sb:?} {f} Hz: opposite sideband only {:.1} dB down", want - image);
                // nothing else above -60 dBc anywhere in +-20 kHz
                let spur = max_db(&o, -20000.0, s * f - 150.0, FS_TX).max(max_db(&o, s * f + 150.0, 20000.0, FS_TX));
                assert!(want - spur >= 60.0, "{sb:?} {f} Hz: spur {:.1} dBc", spur - want);
            }
        }
    }

    #[test]
    fn ssb_passband_and_stopband() {
        // in band flat within 1 dB; 100 Hz and 3300 Hz rejected
        let mut levels = Vec::new();
        for f in [450.0, 800.0, 1500.0, 2200.0, 2550.0] {
            levels.push(power_db(&ssb_48k(Sideband::Usb, &[f]), f, FS_TX));
        }
        let (lo, hi) = levels.iter().fold((f64::MAX, f64::MIN), |(a, b), &v| (a.min(v), b.max(v)));
        assert!(hi - lo < 1.0, "passband ripple {:.2} dB: {levels:?}", hi - lo);
        for f in [80.0, 3300.0] {
            let o = ssb_48k(Sideband::Usb, &[f]);
            let p = max_db(&o, -20000.0, 20000.0, FS_TX);
            assert!(p < -6.0 - 50.0, "{f} Hz passed at {p:.1} dB");
        }
    }

    #[test]
    fn ssb_mic_peak_and_clipping() {
        let mut m = SsbMod::new(SsbConfig { mic_gain_db: 6.0, ..Default::default() }).unwrap();
        let mut o = Vec::new();
        m.process(&tone(1000.0, 0.8, 12000), &mut o);
        let p = m.take_peak();
        assert!((p - 1.6).abs() < 0.01, "{p}");
        assert_eq!(m.take_peak(), 0.0);
        // clipped at full scale: the output stays near 1
        let peak = o[6000..].iter().map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt()).fold(0.0f32, f32::max);
        assert!(peak < 1.5, "{peak}");
    }

    #[test]
    fn compressor_raises_quiet_speech() {
        let mut plain = SsbMod::new(SsbConfig::default()).unwrap();
        let mut comp = SsbMod::new(SsbConfig { compress_db: 12.0, ..Default::default() }).unwrap();
        let a = tone(800.0, 0.05, 24000);
        let (mut o1, mut o2) = (Vec::new(), Vec::new());
        plain.process(&a, &mut o1);
        comp.process(&a, &mut o2);
        let rms = |o: &[C32]| (o[12000..].iter().map(|v| (v[0] * v[0] + v[1] * v[1]) as f64).sum::<f64>() / 12000.0).sqrt();
        let gain = 20.0 * (rms(&o2) / rms(&o1)).log10();
        // 12 dB of compression and the clipper's make-up (0.7 / 0.5)
        let makeup = 20.0 * (0.7f64 / 0.5).log10();
        assert!((gain - 12.0 - makeup).abs() < 1.0, "compression gain {gain:.1} dB");
        assert!((comp.compress_gain_db() - 12.0).abs() < 1.5);
    }

    #[test]
    fn cw_timing_paris() {
        // PARIS + word space = 50 units
        let mut k = CwKeyer::new(20.0, 5.0, FS_BB).unwrap();
        k.push_text("PARIS ");
        let mut e = Vec::new();
        k.process(3 * 12000, &mut e);
        assert!(k.idle());
        let unit = 1.2 / 20.0 * FS_BB;
        // the keyed time between 50 % points: PARIS has 10 dits + 4 dahs ... = 22 units on
        let on = e.iter().filter(|&&v| v >= 0.5).count() as f64;
        assert!((on / unit - 22.0).abs() < 0.2, "on {:.2} units", on / unit);
        // the last 50 % point at 50 - 7 units (the trailing letter + word space)
        let last = e.iter().rposition(|&v| v >= 0.5).unwrap() as f64;
        assert!((last / unit - 43.0).abs() < 0.2, "last {:.2}", last / unit);
        assert_eq!(k.sent().0, "PARIS ");
    }

    #[test]
    fn cw_tokens_and_queue() {
        let (t, dropped) = cw_tokens("cq  de <ar> m0abc~");
        assert_eq!(dropped, 1);
        assert_eq!(t.iter().map(CwToken::text).collect::<String>(), "CQ DE <AR> M0ABC");
        let mut k = CwKeyer::new(25.0, 5.0, FS_BB).unwrap();
        assert_eq!(k.push_text(" TEST"), (4, 0));
        assert_eq!(k.pending(), "TEST");
        let mut e = Vec::new();
        k.process(100, &mut e);
        assert_eq!(k.current().as_deref(), Some("T"));
        assert_eq!(k.pending(), "EST");
        assert!(k.pending_s() > 0.5);
        k.clear();
        e.clear();
        k.process(200, &mut e);
        assert!(k.idle());
        assert_eq!(*e.last().unwrap(), 0.0);
        assert!(CwKeyer::new(4.0, 5.0, FS_BB).is_err());
        assert!(CwKeyer::new(20.0, 16.0, FS_BB).is_err());
    }

    #[test]
    fn cw_keying_bandwidth() {
        // dits at 30 WPM: the keying sidebands fall fast with 5 ms edges
        let mut k = CwKeyer::new(30.0, 5.0, FS_BB).unwrap();
        k.push_text("EEEEEEEEEEEEEEEEEEEE");
        let mut e = Vec::new();
        k.process(24000, &mut e);
        let bb: Vec<C32> = e.iter().map(|&v| [v, 0.0]).collect();
        let mut up = Upsampler::new();
        let mut o = Vec::new();
        up.process(&bb, &mut o);
        let carrier = power_db(&o, 0.0, FS_TX);
        let at = |lo: f64, hi: f64| max_db(&o, lo, hi, FS_TX).max(max_db(&o, -hi, -lo, FS_TX)) - carrier;
        // (dBc: against the 0 Hz line of the 50 % keyed dits; measured
        // -26.6 / -39.7 / -56.5 / -68.1 beyond 100 / 200 / 300 / 500 Hz)
        let (b100, b200, b300, b500) = (at(100.0, 3000.0), at(200.0, 3000.0), at(300.0, 3000.0), at(500.0, 20000.0));
        assert!(b200 < -35.0, "keying sidebands beyond 200 Hz at {b200:.1} dBc");
        assert!(b300 < -50.0, "keying sidebands beyond 300 Hz at {b300:.1} dBc");
        assert!(b500 < -60.0, "keying sidebands beyond 500 Hz at {b500:.1} dBc");
        // hard keying (1-sample edges) would be far wider
        let mut hard = CwKeyer::new(30.0, 1.0, FS_BB).unwrap();
        hard.rise = 1;
        hard.push_text("EEEEEEEEEEEEEEEEEEEE");
        let mut e2 = Vec::new();
        hard.process(24000, &mut e2);
        let bb2: Vec<C32> = e2.iter().map(|&v| [v, 0.0]).collect();
        let mut o2 = Vec::new();
        Upsampler::new().process(&bb2, &mut o2);
        let h300 = max_db(&o2, 300.0, 3000.0, FS_TX) - power_db(&o2, 0.0, FS_TX);
        assert!(h300 > b300 + 20.0, "beyond 300 Hz: shaped {b300:.1} vs hard {h300:.1} dBc");
        assert!(b100 < 0.0);
    }

    #[test]
    fn two_tone_levels() {
        let mut g = ToneGen::new(&[700.0, 1900.0]).unwrap();
        let mut bb = Vec::new();
        g.process(12000, &mut bb);
        let peak = bb.iter().map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt()).fold(0.0f32, f32::max);
        assert!((peak - 1.0).abs() < 1e-3, "PEP {peak}");
        let mut o = Vec::new();
        Upsampler::new().process(&bb, &mut o);
        let o = o.split_off(8000);
        assert!((power_db(&o, 700.0, FS_TX) - -6.02).abs() < 0.2);
        assert!((power_db(&o, 1900.0, FS_TX) - -6.02).abs() < 0.2);
        assert!(power_db(&o, -700.0, FS_TX) < -80.0);
        assert!(ToneGen::new(&[3500.0]).is_err());
    }

    #[test]
    fn limiter_bounds_peaks() {
        let mut l = Limiter::new(FS_BB, 2.0, 20.0);
        let mut x: Vec<C32> = (0..4000).map(|k| if (1000..1100).contains(&k) { [3.0, 0.0] } else { [0.5, 0.0] }).collect();
        l.process(&mut x);
        let peak = x.iter().map(|v| v[0].abs()).fold(0.0f32, f32::max);
        assert!(peak <= 1.0 + 1e-4, "{peak}");
        assert!((l.take_reduction_db() - 9.54).abs() < 0.1);
        // recovered later
        assert!((x[3999][0] - 0.5).abs() < 1e-3);
        // a signal below 1 passes unchanged (delayed)
        let mut l = Limiter::new(FS_BB, 2.0, 100.0);
        let mut y: Vec<C32> = (0..100).map(|k| [0.9 * (k as f32 * 0.1).cos(), 0.0]).collect();
        l.process(&mut y);
        assert!((y[50][0] - 0.9 * ((50 - l.delay()) as f32 * 0.1).cos()).abs() < 1e-6);
    }

    #[test]
    fn upsampler_images() {
        let mut g = ToneGen::new(&[2900.0]).unwrap();
        let mut bb = Vec::new();
        g.process(6000, &mut bb);
        let mut up = Upsampler::new();
        let mut o = Vec::new();
        up.process(&bb, &mut o);
        assert_eq!(o.len(), 24000);
        let o = o.split_off(4000);
        let main = power_db(&o, 2900.0, FS_TX);
        for img in [2900.0 - 12000.0, 2900.0 + 12000.0, 2900.0 - 24000.0 + 48000.0 - 48000.0] {
            assert!(power_db(&o, img, FS_TX) < main - 65.0, "image at {img}");
        }
        let mut v = Vec::new();
        let p = to_iq16(&o[..10], 0.5, &mut v);
        assert!((p - 0.5).abs() < 0.01);
        assert_eq!(v.len(), 20);
    }
}
