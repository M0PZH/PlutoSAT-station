//! Narrowband demodulation on the ARM: 48 kHz complex int16 IQ (one of the
//! FPGA's narrowband channels) to 12 kHz int16 mono audio, USB / LSB / CW,
//! with an AGC.
//!
//! ```text
//!  48 kHz IQ ─[tune NCO]─ HB ↓2 ─ HB ↓2 ─┬─ 12 kHz complex
//!                                         │
//!   ┌─────────────────────────────────────┘
//!   └─[pre-mix −fc]─ HB ↓2 ×s ─ LPF (real taps, I and Q) ─ HB ↑2 ×s ─[post-mix +fp, Re]─ AGC ─ 12 kHz audio
//! ```
//!
//! The sideband / CW filter is a *Weaver* structure: the wanted band is
//! moved to DC (pre-mix by −fc), low-pass filtered with a symmetric real
//! FIR at the lowest rate the band allows (12 kHz / 2^s, s = 1 for SSB, 3
//! for CW), interpolated back and moved to its audio frequency (post-mix
//! by +fp); the real part is the audio.
//!
//! | mode | fc | fp | audio band (−6 dB) |
//! |---|---|---|---|
//! | USB | (lo + hi) / 2 | fc | lo .. hi |
//! | LSB | −(lo + hi) / 2 | fc | lo .. hi (spectrum inverted) |
//! | CW | 0 | pitch | pitch ± bw/2 |
//!
//! All filters are Kaiser-windowed sincs designed at construction; the
//! half-band stages are 70 dB, the channel filter 65 dB (opposite sideband
//! and adjacent signals; measured >= 67 dB opposite-sideband rejection over
//! the passband). Everything is f32 and scalar: the Cortex-A9's NEON does
//! not do IEEE floats, so LLVM does not vectorise float code there.
//!
//! Cost per audio sample (see [`Demod::cost`]): about 100 multiplies for
//! SSB (81-tap channel filter at 6 kHz), 60 for CW (61 taps at 1.5 kHz),
//! +30 with `tune_hz`. Measured: 0.07 % of one host core (EPYC 7K62) per
//! channel; 11 M ARM instructions per second for SSB, 8 M for CW (counted
//! under qemu, armv7 musl build), i.e. an estimated 2-3 % of one 667 MHz
//! Cortex-A9 per channel.
//!
//! The AGC works on the audio: a look-ahead peak detector (the gain is
//! lowered over the look-ahead time *before* a peak reaches the output, so
//! there is no overshoot), hang time, then exponential decay; the gain is
//! limited to `max_gain_db`.

use crate::numpy::kaiser;
use std::f64::consts::PI;

/// Input sample rate.
pub const FS_IN: f64 = 48000.0;
/// Rate after the first decimation and audio output rate.
pub const FS_OUT: f64 = 12000.0;
/// Largest |frequency| at 12 kHz the input decimator keeps clean.
pub const PASS_12K: f64 = 4000.0;
/// Stopband attenuation of the half-band stages and the channel filter.
pub const HB_ATTEN: f64 = 70.0;
pub const LPF_ATTEN: f64 = 65.0;

/// Demodulation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Usb,
    Lsb,
    Cw,
}

impl std::str::FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Mode, String> {
        match s.to_ascii_lowercase().as_str() {
            "usb" => Ok(Mode::Usb),
            "lsb" => Ok(Mode::Lsb),
            "cw" | "cwu" => Ok(Mode::Cw),
            _ => Err(format!("unknown mode '{s}' (usb, lsb, cw)")),
        }
    }
}

/// AGC parameters. Levels are relative to full scale (int16 32767 = 1.0).
#[derive(Debug, Clone, PartialEq)]
pub struct AgcConfig {
    /// false: fixed gain `manual_gain_db`.
    pub enabled: bool,
    /// Output peak level the AGC aims for (default 0.3, about −10 dBFS).
    pub target: f32,
    /// Largest gain (default 70 dB): the noise level with no signal.
    pub max_gain_db: f32,
    /// Gain with the AGC off: audio = IQ amplitude * gain.
    pub manual_gain_db: f32,
    /// Look-ahead (attack) time, ms: audio is delayed by this much.
    pub attack_ms: f32,
    /// Gain held this long after the level drops, ms.
    pub hang_ms: f32,
    /// Then the gain rises with this time constant, ms (8.7 dB per tau).
    pub decay_ms: f32,
}

impl AgcConfig {
    pub fn fast() -> AgcConfig {
        AgcConfig { enabled: true, target: 0.3, max_gain_db: 70.0, manual_gain_db: 0.0, attack_ms: 4.0, hang_ms: 100.0, decay_ms: 100.0 }
    }
    pub fn medium() -> AgcConfig {
        AgcConfig { hang_ms: 300.0, decay_ms: 250.0, ..AgcConfig::fast() }
    }
    pub fn slow() -> AgcConfig {
        AgcConfig { hang_ms: 1000.0, decay_ms: 500.0, ..AgcConfig::fast() }
    }
    /// AGC off, fixed gain.
    pub fn manual(gain_db: f32) -> AgcConfig {
        AgcConfig { enabled: false, manual_gain_db: gain_db, ..AgcConfig::fast() }
    }
}

impl Default for AgcConfig {
    fn default() -> Self {
        AgcConfig::medium()
    }
}

/// Demodulator configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct DemodConfig {
    pub mode: Mode,
    /// SSB audio passband, −6 dB edges, Hz.
    pub ssb_low_hz: f64,
    pub ssb_high_hz: f64,
    /// CW filter −6 dB bandwidth, Hz, centred on the pitch.
    pub cw_bandwidth_hz: f64,
    /// CW BFO pitch: a carrier exactly at the channel centre (+ tune)
    /// sounds at this frequency.
    pub cw_pitch_hz: f64,
    /// The signal at this offset in the 48 kHz channel is demodulated
    /// (fine tuning without moving the FPGA channel), Hz, |tune| < 20 kHz.
    pub tune_hz: f64,
    pub agc: AgcConfig,
}

/// SSB −6 dB edges for a bandwidth the way the presets pick them:
/// 2400 -> 300..2700, 2700 -> 200..2900, 3000 -> 150..3150.
pub fn ssb_edges(bandwidth_hz: f64) -> (f64, f64) {
    let lo = if bandwidth_hz <= 2400.0 {
        300.0
    } else if bandwidth_hz <= 2700.0 {
        200.0
    } else {
        150.0
    };
    (lo, lo + bandwidth_hz)
}

impl DemodConfig {
    /// USB/LSB with a bandwidth (2400, 2700, 3000, ... Hz), medium AGC.
    pub fn ssb(mode: Mode, bandwidth_hz: f64) -> DemodConfig {
        let (lo, hi) = ssb_edges(bandwidth_hz);
        DemodConfig { mode, ssb_low_hz: lo, ssb_high_hz: hi, ..DemodConfig::default() }
    }

    /// CW with a bandwidth (200, 500, ... Hz), pitch 700 Hz, fast AGC.
    pub fn cw(bandwidth_hz: f64) -> DemodConfig {
        DemodConfig { mode: Mode::Cw, cw_bandwidth_hz: bandwidth_hz, agc: AgcConfig::fast(), ..DemodConfig::default() }
    }

    /// For a mode with its default bandwidth (SSB 2.7 kHz, CW 500 Hz).
    pub fn for_mode(mode: Mode) -> DemodConfig {
        match mode {
            Mode::Cw => DemodConfig::cw(500.0),
            m => DemodConfig::ssb(m, 2700.0),
        }
    }
}

impl Default for DemodConfig {
    fn default() -> Self {
        DemodConfig {
            mode: Mode::Usb,
            ssb_low_hz: 200.0,
            ssb_high_hz: 2900.0,
            cw_bandwidth_hz: 500.0,
            cw_pitch_hz: 700.0,
            tune_hz: 0.0,
            agc: AgcConfig::default(),
        }
    }
}

/// Invalid configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct DemodError(pub String);

impl std::fmt::Display for DemodError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DemodError {}

// ------------------------------------------------------------------ filter design

/// Kaiser window length for an attenuation and a transition width
/// (cycles per sample).
pub fn kaiser_len(atten: f64, transition: f64) -> usize {
    ((atten - 7.95) / (2.285 * 2.0 * PI * transition)).ceil() as usize + 1
}

/// Kaiser beta for an attenuation, dB.
pub fn kaiser_beta(atten: f64) -> f64 {
    crate::nbiq::kaiser_beta(atten)
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// Windowed-sinc lowpass, `n` taps (odd), −6 dB at `cutoff` (cycles per
/// sample), DC gain 1.
pub fn lowpass(n: usize, cutoff: f64, atten: f64) -> Vec<f64> {
    let w = kaiser(n, kaiser_beta(atten));
    let c = (n as f64 - 1.0) / 2.0;
    let mut h: Vec<f64> = (0..n).map(|i| 2.0 * cutoff * sinc(2.0 * cutoff * (i as f64 - c)) * w[i]).collect();
    let s: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= s);
    h
}

/// Half-band lowpass passing `pass` (cycles per sample at the higher
/// rate, < 0.25) with `atten` dB above 0.5 - pass. Returns the K
/// coefficients at odd offsets ±1, ±3, .. ±(2K-1) from the centre tap
/// (which is 0.5); length 4K - 1.
pub fn halfband(pass: f64, atten: f64) -> Vec<f32> {
    assert!(pass > 0.0 && pass < 0.25);
    let n0 = kaiser_len(atten, 0.5 - 2.0 * pass);
    let k = (n0 + 1).div_ceil(4).max(1);
    let n = 4 * k - 1;
    let c = 2 * k - 1;
    let w = kaiser(n, kaiser_beta(atten));
    let mut h: Vec<f64> = (0..k).map(|j| 0.5 * sinc((2 * j + 1) as f64 / 2.0) * w[c + 2 * j + 1]).collect();
    let s: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v *= 0.25 / s);
    h.iter().map(|&v| v as f32).collect()
}

/// Full impulse response of a half-band from its odd-offset coefficients.
pub fn halfband_taps(hk: &[f32]) -> Vec<f64> {
    let k = hk.len();
    let n = 4 * k - 1;
    let c = 2 * k - 1;
    let mut h = vec![0.0; n];
    h[c] = 0.5;
    for (j, &v) in hk.iter().enumerate() {
        h[c - 1 - 2 * j] = v as f64;
        h[c + 1 + 2 * j] = v as f64;
    }
    h
}

/// |H(f)| of real taps at f cycles per sample.
pub fn response(h: &[f64], f: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &v) in h.iter().enumerate() {
        let p = 2.0 * PI * f * i as f64;
        re += v * p.cos();
        im -= v * p.sin();
    }
    (re * re + im * im).sqrt()
}

// ------------------------------------------------------------------ building blocks
//
// Block processing on interleaved complex buffers: each filter keeps its
// history at the front of a Vec, appends the new block, computes every
// output on a contiguous window and drops what is no longer needed. No
// per-sample ring bookkeeping, no bounds checks in the inner loops.

pub(crate) type C32 = [f32; 2];

/// sum_j h[j] (x[j] + y[n-1-j]) on complex samples, n = h.len() =
/// x.len() = y.len(); four partial sums (two per rail) so the FPU
/// pipeline is not stalled by one dependency chain.
#[inline(always)]
fn pair_dot(h: &[f32], x: &[C32], y: &[C32]) -> C32 {
    let mut a = [0.0f32; 4];
    let (h2, x2, y2) = (h.chunks_exact(2), x.chunks_exact(2), y.rchunks_exact(2));
    let (hr, xr, yr) = (h2.remainder(), x2.remainder(), y2.remainder());
    for ((h, x), y) in h2.zip(x2).zip(y2) {
        a[0] += h[0] * (x[0][0] + y[1][0]);
        a[1] += h[0] * (x[0][1] + y[1][1]);
        a[2] += h[1] * (x[1][0] + y[0][0]);
        a[3] += h[1] * (x[1][1] + y[0][1]);
    }
    if let (Some(&h), Some(x), Some(y)) = (hr.first(), xr.first(), yr.first()) {
        a[0] += h * (x[0] + y[0]);
        a[1] += h * (x[1] + y[1]);
    }
    [a[0] + a[2], a[1] + a[3]]
}

/// Complex half-band decimator by 2, polyphase: the K non-zero taps only
/// see every second input (`e`, window 2K), the centre tap (0.5) the
/// others (`o`; the one K-1 samples back is at the centre).
#[derive(Clone)]
pub(crate) struct HbDecim {
    h: Vec<f32>,
    e: Vec<C32>,
    o: Vec<C32>,
    odd: bool,
}

impl HbDecim {
    pub(crate) fn new(h: Vec<f32>) -> HbDecim {
        let k = h.len();
        HbDecim { e: vec![[0.0; 2]; 2 * k - 1], o: vec![[0.0; 2]; k - 1], h, odd: false }
    }

    #[inline(always)]
    fn push(&mut self, x: C32) {
        self.odd = !self.odd;
        if self.odd {
            self.o.push(x);
        } else {
            self.e.push(x);
        }
    }

    fn push_all(&mut self, x: &[C32]) {
        let mut x = x;
        if self.odd && !x.is_empty() {
            self.push(x[0]);
            x = &x[1..];
        }
        let pairs = x.chunks_exact(2);
        let rem = pairs.remainder();
        self.o.extend(pairs.clone().map(|p| p[0]));
        self.e.extend(pairs.map(|p| p[1]));
        for &v in rem {
            self.push(v);
        }
    }

    /// Outputs for everything pushed so far. Tap by tap over the whole
    /// block ("transposed"): long, simple inner loops instead of a short
    /// dot product per output.
    fn flush(&mut self, out: &mut Vec<C32>) {
        let k = self.h.len();
        let nout = self.e.len() - (2 * k - 1);
        let start = out.len();
        out.extend(self.o[..nout].iter().map(|c| [0.5 * c[0], 0.5 * c[1]]));
        let y = out[start..].as_flattened_mut();
        let e = self.e.as_flattened();
        for (j, &hj) in self.h.iter().enumerate() {
            let a = &e[2 * (k + j)..][..2 * nout];
            let b = &e[2 * (k - 1 - j)..][..2 * nout];
            for ((y, &a), &b) in y.iter_mut().zip(a).zip(b) {
                *y += hj * (a + b);
            }
        }
        self.e.drain(..nout);
        self.o.drain(..nout);
    }

    pub(crate) fn process(&mut self, inp: &[C32], out: &mut Vec<C32>) {
        self.push_all(inp);
        self.flush(out);
    }
}

/// Complex half-band interpolator by 2 (gain 1): per input, the even
/// output phase is 2 sum_j h[j] (w[K+j] + w[K-1-j]) over the last 2K
/// inputs, the odd one the input K-1 samples back.
#[derive(Clone)]
pub(crate) struct HbInterp {
    h: Vec<f32>,
    w: Vec<C32>,
}

impl HbInterp {
    pub(crate) fn new(h: Vec<f32>) -> HbInterp {
        HbInterp { w: vec![[0.0; 2]; 2 * h.len() - 1], h }
    }

    pub(crate) fn process(&mut self, inp: &[C32], out: &mut Vec<C32>) {
        let k = self.h.len();
        self.w.extend_from_slice(inp);
        let start = out.len();
        out.resize(start + 2 * inp.len(), [0.0; 2]);
        for (o, w) in out[start..].chunks_exact_mut(2).zip(self.w.windows(2 * k)) {
            let (l, r) = w.split_at(k);
            let s = pair_dot(&self.h, r, l);
            o[0] = [2.0 * s[0], 2.0 * s[1]];
            o[1] = r[0];
        }
        self.w.drain(..inp.len());
    }
}

/// Symmetric real FIR (odd length) on a complex signal.
#[derive(Clone)]
pub(crate) struct SymFir {
    /// First half without the centre tap, and the centre tap.
    h: Vec<f32>,
    hc: f32,
    w: Vec<C32>,
}

impl SymFir {
    pub(crate) fn new(taps: &[f64]) -> SymFir {
        let n = taps.len();
        assert!(n % 2 == 1);
        SymFir {
            h: taps[..n / 2].iter().map(|&v| v as f32).collect(),
            hc: taps[n / 2] as f32,
            w: vec![[0.0; 2]; n - 1],
        }
    }

    pub(crate) fn process(&mut self, inp: &[C32], out: &mut Vec<C32>) {
        let c = self.h.len();
        self.w.extend_from_slice(inp);
        let (h, hc) = (&self.h, self.hc);
        out.extend(self.w.windows(2 * c + 1).map(|w| {
            let (l, rest) = w.split_at(c);
            let (m, r) = rest.split_at(1);
            let s = pair_dot(h, l, r);
            [s[0] + hc * m[0][0], s[1] + hc * m[0][1]]
        }));
        self.w.drain(..inp.len());
    }
}

/// exp(j 2 pi f n / fs) by recursion in f64: four phasors for four
/// consecutive samples, each advanced by 4 steps (independent dependency
/// chains), renormalised every 4096 samples.
#[derive(Clone)]
pub(crate) struct Nco {
    p: [[f64; 2]; 4],
    s4: [f64; 2],
    lane: usize,
    n: u32,
}

impl Nco {
    pub(crate) fn new(freq: f64, fs: f64) -> Nco {
        let w = 2.0 * PI * freq / fs;
        let p = [0, 1, 2, 3].map(|k| [(w * k as f64).cos(), (w * k as f64).sin()]);
        Nco { p, s4: [(4.0 * w).cos(), (4.0 * w).sin()], lane: 0, n: 0 }
    }

    #[inline(always)]
    fn adv(p: &mut [f64; 2], s: [f64; 2]) {
        *p = [p[0] * s[0] - p[1] * s[1], p[0] * s[1] + p[1] * s[0]];
    }

    fn renorm(&mut self) {
        for p in self.p.iter_mut() {
            let g = 1.0 / (p[0] * p[0] + p[1] * p[1]).sqrt();
            *p = [p[0] * g, p[1] * g];
        }
    }

    /// Next phasor (cos, sin).
    #[inline(always)]
    fn step(&mut self) -> (f32, f32) {
        let p = &mut self.p[self.lane];
        let out = (p[0] as f32, p[1] as f32);
        Self::adv(p, self.s4);
        self.lane = (self.lane + 1) & 3;
        self.n += 1;
        if self.n == 4096 {
            self.n = 0;
            self.renorm();
        }
        out
    }

    /// Apply `f(sample, cos, sin)` along a block.
    #[inline(always)]
    fn run<T, F: FnMut(&mut T, f32, f32)>(&mut self, buf: &mut [T], mut f: F) {
        let mut i = 0;
        while self.lane != 0 && i < buf.len() {
            let (c, s) = self.step();
            f(&mut buf[i], c, s);
            i += 1;
        }
        let mut chunks = buf[i..].chunks_exact_mut(4);
        for ch in &mut chunks {
            for (x, p) in ch.iter_mut().zip(self.p.iter_mut()) {
                f(x, p[0] as f32, p[1] as f32);
                Self::adv(p, self.s4);
            }
            self.n += 4;
            if self.n >= 4096 {
                self.n = 0;
                self.renorm();
            }
        }
        for x in chunks.into_remainder() {
            let (c, s) = self.step();
            f(x, c, s);
        }
    }

    /// x * exp(j phase), in place.
    pub(crate) fn mix(&mut self, buf: &mut [C32]) {
        self.run(buf, |x, c, s| *x = [x[0] * c - x[1] * s, x[0] * s + x[1] * c]);
    }
}

// ------------------------------------------------------------------ AGC

/// max without a libm call (ARMv7 VFP has no max instruction; NaN-unsafe,
/// which is fine for magnitudes).
#[inline(always)]
fn fmax(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

/// Full scale 1.0 -> int16, clipped, rounded half away from zero (no
/// libm call).
#[inline(always)]
fn to_i16(v: f32) -> i16 {
    let v = (v * 32767.0).clamp(-32767.0, 32767.0);
    (if v >= 0.0 { v + 0.5 } else { v - 0.5 }) as i16
}

/// Sub-block length of the AGC peak detector.
const AGC_SUB: usize = 8;

/// Look-ahead peak AGC on real audio.
#[derive(Clone)]
pub struct Agc {
    cfg: AgcConfig,
    /// look-ahead delay line
    delay: Vec<f32>,
    dpos: usize,
    /// peaks of the last complete sub-blocks (covering >= the look-ahead),
    /// their maximum, and the running peak of the current sub-block
    sub: Vec<f32>,
    spos: usize,
    sub_max: f32,
    cur: f32,
    ncur: usize,
    env: f32,
    hang: u32,
    hang_n: u32,
    k_att: f32,
    k_dec: f32,
    min_env: f32,
    manual: f32,
}

impl Agc {
    pub fn new(cfg: &AgcConfig, fs: f64) -> Agc {
        let look = ((cfg.attack_ms as f64 * 1e-3 * fs).round() as usize).max(1);
        let tau_att = look as f64 / 5.0;
        let max_gain = 10f32.powf(cfg.max_gain_db / 20.0);
        Agc {
            cfg: cfg.clone(),
            delay: vec![0.0; look],
            dpos: 0,
            sub: vec![0.0; look.div_ceil(AGC_SUB)],
            spos: 0,
            sub_max: 0.0,
            cur: 0.0,
            ncur: 0,
            env: cfg.target / max_gain,
            hang: 0,
            hang_n: (cfg.hang_ms as f64 * 1e-3 * fs) as u32,
            k_att: (1.0 - (-1.0 / tau_att).exp()) as f32,
            k_dec: (-1.0 / (cfg.decay_ms.max(0.01) as f64 * 1e-3 * fs)).exp() as f32,
            min_env: cfg.target / max_gain,
            manual: 10f32.powf(cfg.manual_gain_db / 20.0),
        }
    }

    /// Current gain, dB.
    pub fn gain_db(&self) -> f32 {
        if self.cfg.enabled {
            20.0 * (self.cfg.target / self.env.max(self.min_env)).log10()
        } else {
            self.cfg.manual_gain_db
        }
    }

    /// One sample in, one (delayed by the look-ahead) out.
    #[inline]
    pub fn step(&mut self, x: f32) -> f32 {
        if !self.cfg.enabled {
            return x * self.manual;
        }
        // peak over (at least) the look-ahead window, newest sample included
        self.cur = fmax(self.cur, x.abs());
        let m = fmax(self.cur, self.sub_max);
        self.ncur += 1;
        if self.ncur == AGC_SUB {
            self.sub[self.spos] = self.cur;
            self.spos = if self.spos + 1 == self.sub.len() { 0 } else { self.spos + 1 };
            self.sub_max = self.sub.iter().fold(0.0f32, |a, &b| fmax(a, b));
            self.cur = 0.0;
            self.ncur = 0;
        }
        if m >= self.env {
            self.env += self.k_att * (m - self.env);
            self.hang = self.hang_n;
        } else if self.hang > 0 {
            self.hang -= 1;
        } else {
            self.env = m + (self.env - m) * self.k_dec;
        }
        let d = std::mem::replace(&mut self.delay[self.dpos], x);
        self.dpos = if self.dpos + 1 == self.delay.len() { 0 } else { self.dpos + 1 };
        d * (self.cfg.target / fmax(self.env, self.min_env))
    }
}

// ------------------------------------------------------------------ demodulator

/// Operation counts per output (12 kHz) sample, for cost estimates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cost {
    /// Multiplies per audio sample.
    pub mults: f64,
    /// Rate of the channel filter, Hz.
    pub lpf_rate: f64,
    /// Channel filter taps.
    pub lpf_taps: usize,
    /// Decimation / interpolation stages around the channel filter.
    pub stages: usize,
    /// Audio delay through the filters and the AGC, ms (approximate).
    pub delay_ms: f64,
}

/// 48 kHz IQ -> 12 kHz audio demodulator.
pub struct Demod {
    cfg: DemodConfig,
    tune: Option<Nco>,
    hb1: HbDecim,
    hb2: HbDecim,
    pre: Option<Nco>,
    dec: Vec<HbDecim>,
    lpf: SymFir,
    int: Vec<HbInterp>,
    post: Nco,
    agc: Agc,
    cost: Cost,
    in_mults: f64,
    in_delay_ms: f64,
    // scratch
    b0: Vec<C32>,
    b1: Vec<C32>,
    b2: Vec<C32>,
    b3: Vec<f32>,
    b4: Vec<f32>,
}

impl Demod {
    pub fn new(cfg: DemodConfig) -> Result<Demod, DemodError> {
        if cfg.tune_hz.abs() >= 20000.0 {
            return Err(DemodError("tune offset must be within ±20 kHz".into()));
        }
        // 48 -> 24 -> 12 kHz, clean to ±4 kHz
        let h1 = halfband(PASS_12K / FS_IN, HB_ATTEN);
        let h2 = halfband(PASS_12K / (FS_IN / 2.0), HB_ATTEN);
        let mut d = Demod {
            tune: (cfg.tune_hz != 0.0).then(|| Nco::new(-cfg.tune_hz, FS_IN)),
            hb1: HbDecim::new(h1.clone()),
            hb2: HbDecim::new(h2.clone()),
            pre: None,
            dec: Vec::new(),
            lpf: SymFir::new(&[1.0]),
            int: Vec::new(),
            post: Nco::new(0.0, FS_OUT),
            agc: Agc::new(&cfg.agc, FS_OUT),
            cost: Cost { mults: 0.0, lpf_rate: 0.0, lpf_taps: 0, stages: 0, delay_ms: 0.0 },
            // per 12 kHz sample: 2 HB1 + 1 HB2 outputs, I and Q (+ tune NCO at 48 kHz)
            in_mults: 2.0 * (2.0 * (h1.len() + 1) as f64 + (h2.len() + 1) as f64)
                + if cfg.tune_hz != 0.0 { 4.0 * 8.0 } else { 0.0 },
            in_delay_ms: ((4 * h1.len() - 2) as f64 / 2.0 / FS_IN + (4 * h2.len() - 2) as f64 / 2.0 / (FS_IN / 2.0)) * 1e3,
            cfg: cfg.clone(),
            b0: Vec::new(),
            b1: Vec::new(),
            b2: Vec::new(),
            b3: Vec::new(),
            b4: Vec::new(),
        };
        d.set_channel(&cfg)?;
        Ok(d)
    }

    /// Change mode / filter / AGC. The input decimator keeps its state;
    /// the channel filter restarts (a few ms of silence).
    pub fn set_config(&mut self, cfg: DemodConfig) -> Result<(), DemodError> {
        if cfg.tune_hz != self.cfg.tune_hz || cfg.agc != self.cfg.agc {
            let agc_env = self.agc.env;
            *self = Demod::new(cfg)?;
            self.agc.env = agc_env;
            return Ok(());
        }
        self.set_channel(&cfg)?;
        self.cfg = cfg;
        Ok(())
    }

    fn set_channel(&mut self, cfg: &DemodConfig) -> Result<(), DemodError> {
        // fc: centre moved to DC; half: −6 dB half width; tw: transition
        let (fc, fp, half, tw) = match cfg.mode {
            Mode::Usb | Mode::Lsb => {
                let (lo, hi) = (cfg.ssb_low_hz, cfg.ssb_high_hz);
                if !(lo >= 50.0 && hi > lo + 100.0) {
                    return Err(DemodError(format!("bad SSB passband {lo}..{hi} Hz")));
                }
                let tw = (2.0 * lo).min(300.0);
                if hi + tw / 2.0 > PASS_12K {
                    return Err(DemodError(format!("SSB passband above {} Hz", PASS_12K - tw / 2.0)));
                }
                let c = (lo + hi) / 2.0;
                let c = if cfg.mode == Mode::Lsb { -c } else { c };
                (c, c, (hi - lo) / 2.0, tw)
            }
            Mode::Cw => {
                let bw = cfg.cw_bandwidth_hz;
                if !(50.0..=3000.0).contains(&bw) {
                    return Err(DemodError(format!("bad CW bandwidth {bw} Hz")));
                }
                if !(100.0..=3000.0).contains(&cfg.cw_pitch_hz) {
                    return Err(DemodError(format!("bad CW pitch {} Hz", cfg.cw_pitch_hz)));
                }
                (0.0, cfg.cw_pitch_hz, bw / 2.0, bw / 2.0)
            }
        };
        // stopband edge of the channel filter: what the rate changers must keep alias-free
        let p = half + tw / 2.0;
        let mut s = 0;
        while s < 3 && p <= 0.32 * FS_OUT / (2u32 << s) as f64 {
            s += 1;
        }
        let rate = FS_OUT / (1u32 << s) as f64;
        let mut dec = Vec::new();
        let mut int = Vec::new();
        let mut mults = 0.0;
        let mut delay = 0.0;
        for k in 0..s {
            let fs_hi = FS_OUT / (1u32 << k) as f64;
            let h = halfband(p / fs_hi, HB_ATTEN);
            // decimator output and interpolator input run at fs_hi / 2
            mults += 2.0 * 2.0 * (h.len() + 1) as f64 / (1u32 << (k + 1)) as f64;
            delay += 2.0 * (4 * h.len() - 2) as f64 / 2.0 / fs_hi;
            dec.push(HbDecim::new(h.clone()));
            int.push(HbInterp::new(h));
        }
        int.reverse();
        let n = kaiser_len(LPF_ATTEN, tw / rate) | 1;
        let taps = lowpass(n, half / rate, LPF_ATTEN);
        mults += 2.0 * (n / 2 + 1) as f64 / (1u32 << s) as f64;
        delay += (n - 1) as f64 / 2.0 / rate;
        mults += 2.0 + 4.0 + if fc != 0.0 { 4.0 + 4.0 } else { 0.0 };
        self.pre = (fc != 0.0).then(|| Nco::new(-fc, FS_OUT));
        self.post = Nco::new(fp, FS_OUT);
        self.dec = dec;
        self.int = int;
        self.lpf = SymFir::new(&taps);
        self.cost = Cost {
            mults: self.in_mults + mults,
            lpf_rate: rate,
            lpf_taps: n,
            stages: s,
            delay_ms: self.in_delay_ms + delay * 1e3 + if cfg.agc.enabled { cfg.agc.attack_ms as f64 } else { 0.0 },
        };
        Ok(())
    }

    /// The configuration in use.
    pub fn config(&self) -> &DemodConfig {
        &self.cfg
    }

    /// Operation counts and delay.
    pub fn cost(&self) -> Cost {
        self.cost
    }

    /// Current AGC gain, dB.
    pub fn agc_gain_db(&self) -> f32 {
        self.agc.gain_db()
    }

    /// Demodulate interleaved int16 I, Q at 48 kHz and append the 12 kHz
    /// audio to `out` (on average one sample per 4 input samples; CW
    /// produces blocks of 8). Pass whole I/Q pairs: an odd trailing value
    /// is ignored.
    pub fn process(&mut self, iq: &[i16], out: &mut Vec<i16>) {
        const S: f32 = 1.0 / 32768.0;
        let mut x = std::mem::take(&mut self.b0);
        x.clear();
        x.extend(iq.chunks_exact(2).map(|c| [c[0] as f32 * S, c[1] as f32 * S]));
        self.input(&mut x);
        self.b0 = x;
        self.run(|v| out.push(to_i16(v)));
    }

    /// As [`process`](Self::process) on complex f32 (full scale 1.0),
    /// audio as f32 (AGC applied, not clipped) to `sink`.
    pub fn process_f32<S: FnMut(f32)>(&mut self, iq: &[[f32; 2]], sink: S) {
        let mut x = std::mem::take(&mut self.b0);
        x.clear();
        x.extend_from_slice(iq);
        self.input(&mut x);
        self.b0 = x;
        self.run(sink);
    }

    fn input(&mut self, x: &mut [C32]) {
        if let Some(nco) = self.tune.as_mut() {
            nco.mix(x);
        }
        self.hb1.push_all(x);
    }

    fn run<S: FnMut(f32)>(&mut self, mut sink: S) {
        let mut a = std::mem::take(&mut self.b1);
        let mut b = std::mem::take(&mut self.b2);
        a.clear();
        self.hb1.flush(&mut a);
        b.clear();
        self.hb2.process(&a, &mut b);
        // b: 12 kHz complex
        if let Some(nco) = self.pre.as_mut() {
            nco.mix(&mut b);
        }
        for st in self.dec.iter_mut() {
            a.clear();
            st.process(&b, &mut a);
            std::mem::swap(&mut a, &mut b);
        }
        a.clear();
        self.lpf.process(&b, &mut a);
        std::mem::swap(&mut a, &mut b);
        for st in self.int.iter_mut() {
            a.clear();
            st.process(&b, &mut a);
            std::mem::swap(&mut a, &mut b);
        }
        let mut audio = std::mem::take(&mut self.b3);
        audio.clear();
        audio.extend(b.iter().map(|s| s[0]));
        let mut im: Vec<f32> = std::mem::take(&mut self.b4);
        im.clear();
        im.extend(b.iter().map(|s| s[1]));
        // Re(z exp(j phase)) = re cos - im sin
        let mut k = 0;
        self.post.run(&mut audio, |x, c, s| {
            *x = *x * c - im[k] * s;
            k += 1;
        });
        for &v in &audio {
            sink(self.agc.step(v));
        }
        self.b3 = audio;
        self.b4 = im;
        self.b1 = a;
        self.b2 = b;
    }
}
