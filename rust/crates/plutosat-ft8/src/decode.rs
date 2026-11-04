//! The FT8 / FT4 decoder.
//!
//! ```text
//!  12 kHz audio (one slot)
//!   ├─ spectrogram: |FFT|² of symbol-long frames, 1/4-symbol time steps,
//!   │  1/2-tone bins ─ Costas sync score for every (start, frequency)
//!   │  ─ candidates (normalised score >= sync_min, de-duplicated)
//!   └─ one FFT of the whole slot ─ per candidate: cut out ~10 tones around
//!      it, inverse FFT ─ complex baseband at 32 samples
//!      per symbol ─ fine time / frequency search on the Costas symbols
//!      ─ per-symbol tone DFTs ─ soft bit metrics from blocks of 1, 2, 3
//!      (FT4: 1, 2, 4) symbols ─ LDPC belief propagation for each metric
//!      set, then ordered-statistics decoding ─ CRC-14 ─ unpack
//!      ─ subtract the decoded signal, next pass
//! ```
//!
//! The structure follows the published descriptions of the WSJT-X decoder
//! (QEX paper, section 7) and of ft8_lib; the code is an independent
//! implementation.

use crate::fft::{Fft, RealFft, C32};
use crate::ldpc;
use crate::message::{
    payload_to_bytes, unpack, CallHashes, Message, MessageKind, Payload, PAYLOAD_BITS,
};
use crate::wave::{ft4_scramble, gfsk_pulse, tones, Mode, PhaseGen, SAMPLE_RATE, TX_START};
use std::f64::consts::PI;

/// Decoder settings. [`DecoderConfig::new`] gives the defaults per mode.
#[derive(Debug, Clone, PartialEq)]
pub struct DecoderConfig {
    pub mode: Mode,
    /// Audio range searched for the tone-0 frequency, Hz.
    pub freq_min: f32,
    pub freq_max: f32,
    /// Range of time offsets searched (relative to the nominal 0.5 s), s.
    pub dt_min: f32,
    pub dt_max: f32,
    /// Spectrogram time steps per symbol (2 or 4).
    pub time_osr: usize,
    /// Spectrogram frequency bins per tone (2 or 4).
    pub freq_osr: usize,
    /// Normalised Costas sync score a candidate needs.
    pub sync_min: f32,
    /// Largest number of candidates tried per pass.
    pub max_candidates: usize,
    /// Belief-propagation iterations.
    pub ldpc_iterations: usize,
    /// Ordered-statistics decoding: 0 off, 1, or 2 (order 2 over the
    /// `osd_pairs` least reliable basis bits).
    pub osd_order: usize,
    pub osd_pairs: usize,
    /// OSD results with more hard-decision errors than this are rejected.
    pub osd_max_hard_errors: usize,
    /// OSD results whose soft distance exceeds this fraction of the total
    /// |LLR| are rejected (the main false-decode filter; the threshold is
    /// 0.7 times this for message types other than standard).
    pub osd_max_distance: f32,
    /// Decode / subtract passes (1 = no subtraction).
    pub passes: usize,
}

impl DecoderConfig {
    pub fn new(mode: Mode) -> DecoderConfig {
        match mode {
            Mode::Ft8 => DecoderConfig {
                mode,
                freq_min: 100.0,
                freq_max: 3100.0,
                dt_min: -2.0,
                dt_max: 2.5,
                time_osr: 4,
                freq_osr: 2,
                sync_min: 1.4,
                max_candidates: 300,
                ldpc_iterations: 30,
                osd_order: 2,
                osd_pairs: 20,
                osd_max_hard_errors: 40,
                osd_max_distance: 0.065,
                passes: 3,
            },
            Mode::Ft4 => DecoderConfig {
                mode,
                freq_min: 100.0,
                freq_max: 3100.0,
                dt_min: -1.0,
                dt_max: 1.5,
                time_osr: 4,
                freq_osr: 4,
                sync_min: 1.4,
                max_candidates: 200,
                ldpc_iterations: 30,
                osd_order: 2,
                osd_pairs: 20,
                osd_max_hard_errors: 40,
                osd_max_distance: 0.065,
                passes: 3,
            },
        }
    }
}

/// One decoded message.
#[derive(Debug, Clone, PartialEq)]
pub struct Decode {
    pub mode: Mode,
    /// Slot start, as passed by the caller (e.g. UTC seconds).
    pub slot_time: i64,
    /// Start time relative to the nominal 0.5 s after the slot start, s.
    pub dt: f32,
    /// Tone-0 audio frequency, Hz.
    pub freq_hz: f32,
    /// SNR in 2500 Hz, dB (WSJT-X convention, floor -24 dB).
    pub snr_db: f32,
    pub message: Message,
    /// The 77 payload bits, packed MSB first.
    pub payload: [u8; 10],
    /// The CRC-14 matched (always true for reported decodes).
    pub crc_ok: bool,
    /// Channel hard decisions that disagree with the decoded codeword.
    pub hard_errors: u32,
    /// Found by ordered-statistics decoding (BP failed).
    pub osd: bool,
    /// Symbols per soft-metric block of the successful metric set.
    pub nsym: u8,
    /// Decoding pass (1 = first, before any subtraction).
    pub pass: u8,
    /// Normalised sync score of the candidate.
    pub sync: f32,
    /// Low-confidence decode (OSD near its acceptance limit): show with a "?".
    pub suspect: bool,
}

/// Work done by the last decode (times in seconds; zero on wasm32, which
/// has no clock).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub candidates: usize,
    pub bp_runs: usize,
    pub osd_runs: usize,
    pub decodes: usize,
    pub t_total: f64,
    /// part of t_candidates
    pub t_spectrogram: f64,
    pub t_candidates: f64,
    pub t_fft: f64,
    pub t_bp: f64,
    pub t_osd: f64,
    pub t_refine: f64,
    pub t_subtract: f64,
}

/// A stopwatch that does nothing on wasm32 (no clock there).
struct Clock(#[cfg(not(target_arch = "wasm32"))] std::time::Instant);

impl Clock {
    #[inline]
    fn now() -> Clock {
        Clock(
            #[cfg(not(target_arch = "wasm32"))]
            std::time::Instant::now(),
        )
    }
    #[inline]
    fn secs(&self) -> f64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.elapsed().as_secs_f64()
        }
        #[cfg(target_arch = "wasm32")]
        {
            0.0
        }
    }
}

struct Candidate {
    /// Half-tone bin of tone 0.
    bin: usize,
    /// Start of channel symbol 0 in spectrogram steps (may be negative).
    step: isize,
    score: f32,
}

/// Decoder state: FFT plans, buffers and the callsign hash table that
/// persists from slot to slot.
pub struct Decoder {
    cfg: DecoderConfig,
    hashes: CallHashes,
    // whole-slot FFT
    nslot: usize,
    big: RealFft,
    spec: Vec<C32>,
    // spectrogram
    frame: RealFft,
    frame_out: Vec<C32>,
    // baseband
    m: usize,
    ifft: Fft,
    bb: Vec<C32>,
    bb_scratch: Vec<C32>,
    /// e^{-j 2 pi t n / sps2}
    tone_tw: Vec<C32>,
    /// Noise power per spectrogram bin (from bin `base_lo`), for the SNR.
    baseline: Vec<f32>,
    base_lo: usize,
    stats: Stats,
    /// time steps per symbol of the current pass's spectrogram
    osr: usize,
    /// GFSK pulse at 12 kHz (for the subtraction)
    pulse: Vec<f32>,
    /// symbol DFTs [symbol][tone] and the de-rotated baseband of the candidate
    cs: Vec<C32>,
    y: Vec<C32>,
}

fn percentile(v: &[f32], p: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[((s.len() - 1) as f32 * p) as usize]
}

/// sin and cos of 2 pi x (x in cycles), |error| < 4e-6.
#[inline]
fn sincos_cycles(x: f64) -> (f32, f32) {
    #[inline]
    fn sin2pi(mut y: f32) -> f32 {
        // y in [-0.5, 0.5)
        if y > 0.25 {
            y = 0.5 - y;
        } else if y < -0.25 {
            y = -0.5 - y;
        }
        let a = y * std::f32::consts::TAU;
        let a2 = a * a;
        a * (1.0
            + a2 * (-1.0 / 6.0
                + a2 * (1.0 / 120.0 + a2 * (-1.0 / 5040.0 + a2 * (1.0 / 362_880.0)))))
    }
    // fractional part without floor() (a libm call on 32-bit ARM)
    let mut f = (x - (x as i64) as f64) as f32;
    if f < 0.0 {
        f += 1.0;
    }
    if f >= 1.0 {
        f -= 1.0;
    }
    let ys = if f >= 0.5 { f - 1.0 } else { f };
    let mut fc = f + 0.25;
    if fc >= 1.0 {
        fc -= 1.0;
    }
    let yc = if fc >= 0.5 { fc - 1.0 } else { fc };
    (sin2pi(ys), sin2pi(yc))
}

impl Decoder {
    pub fn new(cfg: DecoderConfig) -> Decoder {
        let mode = cfg.mode;
        let nslot = mode.slot_samples();
        let nsps = mode.symbol_samples();
        // baseband: FT8 200 Hz (32 samples/symbol), FT4 666.7 Hz (32)
        let sps2 = match mode {
            Mode::Ft8 => 32,
            Mode::Ft4 => 32,
        };
        let decim = nsps / sps2;
        let m = nslot / decim;
        let mut tone_tw = Vec::with_capacity(mode.num_tones() * sps2);
        for t in 0..mode.num_tones() {
            for n in 0..sps2 {
                tone_tw.push(C32::expj(-2.0 * PI * (t * n) as f64 / sps2 as f64));
            }
        }
        Decoder {
            hashes: CallHashes::default(),
            nslot,
            big: RealFft::new(nslot),
            spec: vec![C32::default(); nslot / 2 + 1],
            frame: RealFft::new(cfg.freq_osr * nsps),
            frame_out: vec![C32::default(); cfg.freq_osr * nsps / 2 + 1],
            m,
            ifft: Fft::new(m, true),
            bb: vec![C32::default(); m],
            bb_scratch: vec![C32::default(); m],
            tone_tw,
            cs: Vec::new(),
            y: Vec::new(),
            baseline: Vec::new(),
            base_lo: 0,
            stats: Stats::default(),
            osr: cfg.time_osr,
            pulse: gfsk_pulse(nsps, mode.bt() as f64),
            cfg,
        }
    }

    /// Counters and stage times of the last [`Decoder::decode`] call.
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn config(&self) -> &DecoderConfig {
        &self.cfg
    }

    /// Changes settings of the same mode (a different mode needs a new decoder).
    pub fn set_config(&mut self, cfg: DecoderConfig) {
        assert_eq!(cfg.mode, self.cfg.mode, "mode change needs a new Decoder");
        if cfg.freq_osr != self.cfg.freq_osr {
            let nsps = cfg.mode.symbol_samples();
            self.frame = RealFft::new(cfg.freq_osr * nsps);
            self.frame_out = vec![C32::default(); cfg.freq_osr * nsps / 2 + 1];
        }
        self.cfg = cfg;
    }

    /// The callsign hash table (filled from decoded messages; add your own
    /// and your partners' calls so hashed calls resolve).
    pub fn hashes(&mut self) -> &mut CallHashes {
        &mut self.hashes
    }

    fn sps2(&self) -> usize {
        match self.cfg.mode {
            Mode::Ft8 => 32,
            Mode::Ft4 => 32,
        }
    }

    fn fs2(&self) -> f32 {
        self.sps2() as f32 / self.cfg.mode.symbol_time()
    }

    /// Decodes one slot of 16-bit audio at 12 kHz (see [`Decoder::decode`]).
    pub fn decode_i16(&mut self, audio: &[i16], slot_time: i64) -> Vec<Decode> {
        let x: Vec<f32> = audio.iter().map(|&v| v as f32).collect();
        self.decode(&x, slot_time)
    }

    /// Decodes one slot of 12 kHz audio. `audio[0]` is the slot boundary
    /// (shorter input is zero padded, longer is cut to the slot length).
    /// Results are sorted by frequency.
    pub fn decode(&mut self, audio: &[f32], slot_time: i64) -> Vec<Decode> {
        let mut x = vec![0f32; self.nslot];
        let n = audio.len().min(self.nslot);
        x[..n].copy_from_slice(&audio[..n]);
        self.stats = Stats::default();
        let t_all = Clock::now();
        let mut out: Vec<Decode> = Vec::new();
        let mut tried: Vec<(f32, f32)> = Vec::new();
        let mut last_new: Vec<f32> = Vec::new();
        for pass in 1..=self.cfg.passes.max(1) {
            let before = out.len();
            self.osr = self.cfg.time_osr;
            let new = self.decode_pass(&x, slot_time, pass as u8, &out, &mut tried, &last_new);
            last_new = new.iter().map(|d| d.freq_hz).collect();
            if new.is_empty() {
                break;
            }
            for d in &new {
                if pass < self.cfg.passes {
                    let t = Clock::now();
                    self.subtract(&mut x, d);
                    self.stats.t_subtract += t.secs();
                }
            }
            out.extend(new);
            if out.len() == before {
                break;
            }
        }
        self.stats.decodes = out.len();
        self.stats.t_total = t_all.secs();
        out.sort_by(|a, b| {
            a.freq_hz
                .partial_cmp(&b.freq_hz)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    fn spectrogram(&mut self, x: &[f32]) -> (Vec<f32>, usize, usize, usize) {
        let mode = self.cfg.mode;
        let nsps = mode.symbol_samples();
        let step = nsps / self.osr;
        let fo = self.cfg.freq_osr;
        let sub_tone = mode.tone_spacing() / fo as f32;
        let b_lo = (self.cfg.freq_min / sub_tone).floor().max(1.0) as usize;
        let b_hi = ((self.cfg.freq_max / sub_tone).ceil() as usize + fo * mode.num_tones())
            .min(fo * nsps / 2 - 1);
        let nb = b_hi - b_lo + 1;
        let nt = (self.nslot - nsps) / step + 1;
        let mut p = vec![0f32; nt * nb];
        for t in 0..nt {
            let seg = &x[t * step..t * step + nsps];
            self.frame.process(seg, &mut self.frame_out);
            let row = &mut p[t * nb..(t + 1) * nb];
            for (b, v) in row.iter_mut().enumerate() {
                *v = self.frame_out[b_lo + b].norm2();
            }
        }
        (p, nt, nb, b_lo)
    }

    /// Noise baseline: the time-averaged spectrum's 10th percentile within
    /// +-250 Hz, on a grid of 8 bins, linearly interpolated.
    fn set_baseline(&mut self, p: &[f32], nt: usize, nb: usize, b_lo: usize) {
        let mut avg = vec![0f32; nb];
        for t in 0..nt {
            for (b, a) in avg.iter_mut().enumerate() {
                *a += p[t * nb + b];
            }
        }
        for a in avg.iter_mut() {
            *a /= nt as f32;
        }
        let sub = self.cfg.mode.tone_spacing() / self.cfg.freq_osr as f32;
        let w = (250.0 / sub).round() as isize;
        let grid = 8usize;
        let pts: Vec<(usize, f32)> = (0..nb)
            .step_by(grid)
            .chain(std::iter::once(nb - 1))
            .map(|c| {
                let a = (c as isize - w).max(0) as usize;
                let b = ((c as isize + w) as usize).min(nb - 1);
                (c, percentile(&avg[a..=b], 0.1))
            })
            .collect();
        let mut base = vec![0f32; nb];
        for win in pts.windows(2) {
            let ((c0, v0), (c1, v1)) = (win[0], win[1]);
            for b in c0..=c1 {
                let f = if c1 > c0 {
                    (b - c0) as f32 / (c1 - c0) as f32
                } else {
                    0.0
                };
                base[b] = v0 + (v1 - v0) * f;
            }
        }
        // 10th percentile of a 5 %-sd average sits 0.3 dB below its mean
        for v in base.iter_mut() {
            *v *= 1.07;
        }
        self.baseline = base;
        self.base_lo = b_lo;
    }

    fn candidates(&mut self, x: &[f32]) -> Vec<Candidate> {
        let mode = self.cfg.mode;
        let ntones = mode.num_tones();
        let osr = self.osr as isize;
        let nsps = mode.symbol_samples();
        let step = (nsps / self.osr) as f32;
        let t = Clock::now();
        let (p, nt, nb, b_lo) = self.spectrogram(x);
        self.stats.t_spectrogram += t.secs();
        self.set_baseline(&p, nt, nb, b_lo);
        let groups = mode.sync_groups();
        let ng = groups.len();
        // sum of the ntones tone bins starting at each bin
        let fo = self.cfg.freq_osr;
        let nbase = nb - fo * (ntones - 1);
        let mut s8 = vec![0f32; nt * nbase];
        for t in 0..nt {
            for b in 0..nbase {
                let mut s = 0.0;
                for k in 0..ntones {
                    s += p[t * nb + b + fo * k];
                }
                s8[t * nbase + b] = s;
            }
        }
        let lead = mode.lead_symbols() as f32 * mode.symbol_time();
        let j_of = |dt: f32| ((TX_START + dt + lead) * SAMPLE_RATE / step).round() as isize;
        let (j0, j1, jn) = (j_of(self.cfg.dt_min), j_of(self.cfg.dt_max), j_of(0.0));
        let fmin_b = (self.cfg.freq_min / (mode.tone_spacing() / fo as f32)).round() as usize;
        let fmax_b = (self.cfg.freq_max / (mode.tone_spacing() / fo as f32)).round() as usize;
        let mut red = vec![0f32; nbase];
        let mut jred = vec![0isize; nbase];
        let mut red2 = vec![0f32; nbase];
        let mut jred2 = vec![0isize; nbase];
        // per time offset j: sums over the sync symbols for all bins at once
        // (contiguous rows; [group][bin])
        let mut ta = vec![0f32; ng * nbase];
        let mut t0 = vec![0f32; ng * nbase];
        let blo = fmin_b.saturating_sub(b_lo).min(nbase);
        let bhi = (fmax_b + 1).saturating_sub(b_lo).min(nbase);
        let inv = 1.0 / (ntones - 1) as f32;
        for j in j0..=j1 {
            ta.iter_mut().for_each(|v| *v = 0.0);
            t0.iter_mut().for_each(|v| *v = 0.0);
            for g in 0..ng {
                let (start, costas) = groups[g];
                let tag = &mut ta[g * nbase..(g + 1) * nbase];
                let t0g = &mut t0[g * nbase..(g + 1) * nbase];
                for (k, &c) in costas.iter().enumerate() {
                    let t = j + osr * (start + k) as isize;
                    if t < 0 || t >= nt as isize {
                        continue;
                    }
                    let t = t as usize;
                    let off = fo * c as usize;
                    let prow = &p[t * nb + off..t * nb + off + nbase];
                    let srow = &s8[t * nbase..(t + 1) * nbase];
                    for ((a, z), (&pv, &sv)) in tag
                        .iter_mut()
                        .zip(t0g.iter_mut())
                        .zip(prow.iter().zip(srow))
                    {
                        *a += pv;
                        *z += sv;
                    }
                }
            }
            let near_nominal = (j - jn).abs() <= 2 * osr;
            for b in blo..bhi {
                let ratio = |a: f32, z: f32| {
                    if z - a > 0.0 {
                        a / ((z - a) * inv)
                    } else {
                        0.0
                    }
                };
                let (mut sa, mut sz) = (0f32, 0f32);
                for g in 0..ng {
                    sa += ta[g * nbase + b];
                    sz += t0[g * nbase + b];
                }
                let (fa, fz) = (ta[b], t0[b]);
                let (la, lz) = (ta[(ng - 1) * nbase + b], t0[(ng - 1) * nbase + b]);
                let s = ratio(sa, sz)
                    .max(ratio(sa - fa, sz - fz))
                    .max(ratio(sa - la, sz - lz));
                if s > red[b] {
                    red[b] = s;
                    jred[b] = j;
                }
                if near_nominal && s > red2[b] {
                    red2[b] = s;
                    jred2[b] = j;
                }
            }
        }
        let active: Vec<f32> = (0..nbase)
            .filter(|&b| red[b] > 0.0)
            .map(|b| red[b])
            .collect();
        let base = percentile(&active, 0.4).max(1e-12);
        let mut cands: Vec<Candidate> = Vec::new();
        for b in 0..nbase {
            if red[b] / base >= self.cfg.sync_min {
                cands.push(Candidate {
                    bin: b + b_lo,
                    step: jred[b],
                    score: red[b] / base,
                });
            }
            if jred2[b] != jred[b] && red2[b] / base >= self.cfg.sync_min {
                cands.push(Candidate {
                    bin: b + b_lo,
                    step: jred2[b],
                    score: red2[b] / base,
                });
            }
        }
        cands.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut kept: Vec<Candidate> = Vec::new();
        for c in cands {
            let dup = kept.iter().any(|k| {
                (k.bin as isize - c.bin as isize).abs() <= fo as isize / 2
                    && (k.step - c.step).abs() <= osr / 2
            });
            if !dup {
                kept.push(c);
                if kept.len() >= self.cfg.max_candidates {
                    break;
                }
            }
        }
        kept
    }

    /// Complex baseband of the band around `f0` (tone 0 at 0 Hz) into self.bb.
    /// Returns the frequency actually used for 0 Hz.
    /// `shift`: baseband samples to advance (bb'[n] = bb(n + shift)).
    fn downconvert(&mut self, f0: f32, shift: f32) -> f32 {
        let mode = self.cfg.mode;
        let tone = mode.tone_spacing();
        let dfb = SAMPLE_RATE / self.nslot as f32;
        let i0 = (f0 / dfb).round() as isize;
        let lo = (-1.5 * tone / dfb).round() as isize;
        let hi = ((mode.num_tones() as f32 + 0.5) * tone / dfb).round() as isize;
        let taper = (0.5 * tone / dfb).round().max(1.0) as isize;
        for v in self.bb.iter_mut() {
            *v = C32::default();
        }
        let scale = 1.0 / self.nslot as f32;
        let m = self.m as isize;
        for k in lo..=hi {
            let i = i0 + k;
            if i < 0 || i as usize >= self.spec.len() {
                continue;
            }
            let w = if k - lo < taper {
                0.5 * (1.0 - (std::f32::consts::PI * (k - lo) as f32 / taper as f32).cos())
            } else if hi - k < taper {
                0.5 * (1.0 - (std::f32::consts::PI * (hi - k) as f32 / taper as f32).cos())
            } else {
                1.0
            };
            let mut v = self.spec[i as usize].scale(w * scale);
            if shift != 0.0 {
                v = v * C32::expj(2.0 * PI * k as f64 * shift as f64 / m as f64);
            }
            self.bb[k.rem_euclid(m) as usize] = v;
        }
        self.ifft.process(&mut self.bb, &mut self.bb_scratch);
        i0 as f32 * dfb
    }

    #[inline]
    fn bb_at(&self, i: isize) -> C32 {
        if i < 0 || i as usize >= self.m {
            C32::default()
        } else {
            self.bb[i as usize]
        }
    }

    /// Costas sync power at baseband sample `i0` (start of symbol 0) and
    /// frequency offset `df`.
    fn sync_power(&self, i0: isize, df: f32, groups: &[(usize, &[u8])]) -> f32 {
        let sps2 = self.sps2();
        let ntones = self.cfg.mode.num_tones();
        // tone references with the frequency offset applied
        let step = C32::expj(-2.0 * PI * (df / self.fs2()) as f64);
        let mut refs = [C32::default(); 8 * 32];
        let mut rot = C32::new(1.0, 0.0);
        for n in 0..sps2 {
            for t in 0..ntones {
                refs[t * sps2 + n] = self.tone_tw[t * sps2 + n] * rot;
            }
            rot = rot * step;
        }
        let mut total = 0.0;
        for &(start, costas) in groups {
            for (k, &c) in costas.iter().enumerate() {
                let base = i0 + ((start + k) * sps2) as isize;
                if base + sps2 as isize <= 0 || base >= self.m as isize {
                    continue;
                }
                let r = &refs[c as usize * sps2..(c as usize + 1) * sps2];
                let mut acc = C32::default();
                if base >= 0 && base as usize + sps2 <= self.m {
                    let seg = &self.bb[base as usize..base as usize + sps2];
                    for n in 0..sps2 {
                        acc += seg[n] * r[n];
                    }
                } else {
                    for n in 0..sps2 {
                        acc += self.bb_at(base + n as isize) * r[n];
                    }
                }
                total += acc.norm2();
            }
        }
        total
    }

    /// One pass. `tried`: (frequency, time) of candidates attempted in
    /// earlier passes; they are attempted again only near signals
    /// subtracted after the previous pass (`last_new` frequencies), since
    /// nothing else changed for them.
    fn decode_pass(
        &mut self,
        x: &[f32],
        slot_time: i64,
        pass: u8,
        prev: &[Decode],
        tried: &mut Vec<(f32, f32)>,
        last_new: &[f32],
    ) -> Vec<Decode> {
        let mode = self.cfg.mode;
        let tone = mode.tone_spacing();
        let step = mode.symbol_samples() / self.osr;
        let lead = mode.lead_symbols() as f32 * mode.symbol_time();
        let t = Clock::now();
        let cands = self.candidates(x);
        self.stats.t_candidates += t.secs();
        let t = Clock::now();
        self.big.process(x, &mut self.spec);
        self.stats.t_fft += t.secs();
        self.stats.candidates += cands.len();
        let mut found: Vec<Decode> = Vec::new();
        for c in &cands {
            let f_c = c.bin as f32 * tone / self.cfg.freq_osr as f32;
            let t_c = c.step as f32 * step as f32 / SAMPLE_RATE;
            // skip candidates on top of signals already decoded
            let near = |d: &Decode| {
                (d.freq_hz - f_c).abs() < 0.6 * tone
                    && (d.dt + TX_START + lead - t_c).abs() < 0.5 * mode.symbol_time()
            };
            if found.iter().any(near) || prev.iter().any(near) {
                continue;
            }
            if pass > 1 {
                let bw = (mode.num_tones() + 2) as f32 * tone;
                let changed = last_new.iter().any(|&f| (f - f_c).abs() < bw);
                let seen = tried.iter().any(|&(f, t)| {
                    (f - f_c).abs() < 0.6 * tone && (t - t_c).abs() < 0.5 * mode.symbol_time()
                });
                if seen && !changed {
                    continue;
                }
            }
            tried.push((f_c, t_c));
            let span = (step / (mode.symbol_samples() / self.sps2())) as isize + 2;
            let Some(mut d) = self.try_candidate(f_c, t_c, span, pass, slot_time) else {
                continue;
            };
            if found
                .iter()
                .chain(prev.iter())
                .any(|o| o.payload == d.payload)
            {
                continue;
            }
            d.sync = c.score;
            found.push(d);
        }
        found
    }

    /// Decodes a signal near a given tone-0 frequency (+-0.4 tone) and
    /// time offset (+-0.2 s), e.g. a QSO partner's, without the candidate
    /// search. Returns None if nothing decodes there.
    pub fn decode_at(
        &mut self,
        audio: &[f32],
        slot_time: i64,
        freq_hz: f32,
        dt: f32,
    ) -> Option<Decode> {
        let mut x = vec![0f32; self.nslot];
        let n = audio.len().min(self.nslot);
        x[..n].copy_from_slice(&audio[..n]);
        self.big.process(&x, &mut self.spec);
        self.osr = self.cfg.time_osr;
        let (p, nt, nb, b_lo) = self.spectrogram(&x);
        self.set_baseline(&p, nt, nb, b_lo);
        let mode = self.cfg.mode;
        let t_c = TX_START + dt + mode.lead_symbols() as f32 * mode.symbol_time();
        let span = (0.2 * self.fs2()).ceil() as isize;
        self.try_candidate(freq_hz, t_c, span, 1, slot_time)
    }

    /// Fine sync, symbol extraction and decoding of one candidate at
    /// tone-0 frequency `f_c` and channel-symbol-0 time `t_c` (s from the
    /// slot start), searching +-`span` baseband samples. Needs self.spec.
    fn try_candidate(
        &mut self,
        f_c: f32,
        t_c: f32,
        span: isize,
        pass: u8,
        slot_time: i64,
    ) -> Option<Decode> {
        let mode = self.cfg.mode;
        let tone = mode.tone_spacing();
        let sps2 = self.sps2();
        let fs2 = self.fs2();
        let groups = mode.sync_groups();
        let lead = mode.lead_symbols() as f32 * mode.symbol_time();
        let fbase = self.downconvert(f_c, 0.0);
        let _ = sps2;
        // fine time search
        let i_c = (t_c * fs2).round() as isize;
        let mut best = (f32::MIN, i_c);
        for i in i_c - span..=i_c + span {
            let s = self.sync_power(i, 0.0, &groups);
            if s > best.0 {
                best = (s, i);
            }
        }
        // fine frequency search
        let fstep = tone * 0.08;
        let mut fbest = (f32::MIN, 0i32);
        let mut fs_vals = [0f32; 11];
        for (q, v) in fs_vals.iter_mut().enumerate() {
            let df = (q as i32 - 5) as f32 * fstep;
            *v = self.sync_power(best.1, df, &groups);
            if *v > fbest.0 {
                fbest = (*v, q as i32 - 5);
            }
        }
        let mut df = fbest.1 as f32 * fstep;
        let qi = (fbest.1 + 5) as usize;
        if qi > 0 && qi < 10 {
            let (a, b, cc) = (fs_vals[qi - 1], fs_vals[qi], fs_vals[qi + 1]);
            let den = a - 2.0 * b + cc;
            if den < 0.0 {
                df += (0.5 * (a - cc) / den).clamp(-0.5, 0.5) * fstep;
            }
        }
        // time refinement at the final frequency
        let mut tb = (f32::MIN, best.1);
        let mut tv = [0f32; 5];
        for (q, v) in tv.iter_mut().enumerate() {
            let i = best.1 + q as isize - 2;
            *v = self.sync_power(i, df, &groups);
            if *v > tb.0 {
                tb = (*v, i);
            }
        }
        let i0 = tb.1;
        let qi = (i0 - best.1 + 2) as usize;
        let mut tfrac = 0.0;
        if qi > 0 && qi < 4 {
            let (a, b, cc) = (tv[qi - 1], tv[qi], tv[qi + 1]);
            let den = a - 2.0 * b + cc;
            if den < 0.0 {
                tfrac = (0.5 * (a - cc) / den).clamp(-0.5, 0.5);
            }
        }
        self.symbols(i0, df);
        if !self.sync_ok(&groups) {
            return None;
        }
        // fractional-sample timing for the symbol DFTs
        if tfrac.abs() > 0.1 {
            self.downconvert(f_c, tfrac);
            self.symbols(i0, df);
        }
        let cs = std::mem::take(&mut self.cs);
        let r = self.decode_symbols(&cs, pass, slot_time);
        self.cs = cs;
        let (mut d, ps) = r?;
        // refine time and frequency from the phases of the decoded symbols
        let t = Clock::now();
        let applied = if tfrac.abs() > 0.1 { tfrac } else { 0.0 };
        let tn = tones(mode, &crate::message::payload_from_bytes(&d.payload));
        let (eps, ddf) = self.refine_phase(&tn);
        // second iteration with the symbols re-cut at the new timing
        let mut shift = applied + eps;
        let mut df = df + ddf;
        let i1 = i0 + shift.round() as isize;
        let frac = shift - shift.round();
        self.downconvert(f_c, frac);
        self.symbols(i1, df);
        let (eps2, ddf2) = self.refine_phase(&tn);
        shift = (i1 - i0) as f32 + frac + eps2;
        df += ddf2;
        let t0 = (i0 as f32 + shift) / fs2 - lead;
        self.stats.t_refine += t.secs();
        d.freq_hz = fbase + df;
        d.dt = t0 - TX_START;
        // SNR against the noise baseline of the spectrum (robust to strong,
        // distorted or crowded signals); the in-band estimate otherwise
        if let Some(noise) = self.noise_at(d.freq_hz + 0.5 * (mode.num_tones() - 1) as f32 * tone) {
            let decim = (mode.symbol_samples() / sps2) as f64;
            let n_cs = noise as f64 / (decim * decim);
            let ratio = (ps / n_cs.max(1e-30) - 1.0).max(1e-3);
            let snr = 10.0 * ratio.log10() - 10.0 * (2500.0 * mode.symbol_time() as f64).log10()
                + snr_correction(mode);
            d.snr_db = (snr as f32).max(-24.0).round();
        }
        Some(d)
    }

    /// Noise power per spectrogram bin at an audio frequency, from the
    /// baseline of the last spectrogram.
    fn noise_at(&self, f: f32) -> Option<f32> {
        if self.baseline.is_empty() {
            return None;
        }
        let sub = self.cfg.mode.tone_spacing() / self.cfg.freq_osr as f32;
        let b = (f / sub).round() as isize - self.base_lo as isize;
        let b = b.clamp(0, self.baseline.len() as isize - 1) as usize;
        Some(self.baseline[b])
    }

    /// Per-symbol tone DFTs into self.cs, symbol 0 at baseband sample `i0`,
    /// tone 0 at `df` Hz.
    fn symbols(&mut self, i0: isize, df: f32) {
        let mode = self.cfg.mode;
        let sps2 = self.sps2();
        let fs2 = self.fs2();
        let nn = mode.num_symbols();
        let ntones = mode.num_tones();
        let mut y = std::mem::take(&mut self.y);
        y.resize(nn * sps2, C32::default());
        let step = C32::expj(-2.0 * PI * (df / fs2) as f64);
        let mut rot = C32::new(1.0, 0.0);
        for (n, v) in y.iter_mut().enumerate() {
            if n % 256 == 0 {
                // renormalise the recursive phasor
                let (s, co) = sincos_cycles(-(df as f64) * n as f64 / fs2 as f64);
                rot = C32::new(co, s);
            }
            *v = self.bb_at(i0 + n as isize) * rot;
            rot = rot * step;
        }
        self.cs.resize(nn * ntones, C32::default());
        for k in 0..nn {
            for t in 0..ntones {
                let tw = &self.tone_tw[t * sps2..(t + 1) * sps2];
                let mut acc = C32::default();
                for n in 0..sps2 {
                    acc += y[k * sps2 + n] * tw[n];
                }
                self.cs[k * ntones + t] = acc;
            }
        }
        self.y = y;
    }

    /// Hard-decision check of the Costas symbols: more than 6 of 21 (FT8)
    /// / 4 of 16 (FT4) must be right.
    fn sync_ok(&self, groups: &[(usize, &[u8])]) -> bool {
        let ntones = self.cfg.mode.num_tones();
        let mut nsync = 0;
        let mut ncostas = 0;
        for &(start, costas) in groups {
            for (k, &ct) in costas.iter().enumerate() {
                let row = &self.cs[(start + k) * ntones..(start + k + 1) * ntones];
                let am = (0..ntones)
                    .max_by(|&a, &b| row[a].norm2().partial_cmp(&row[b].norm2()).unwrap())
                    .unwrap();
                nsync += (am == ct as usize) as usize;
                ncostas += 1;
            }
        }
        nsync * 21 > 6 * ncostas
    }

    /// Fine time / frequency estimate of a decoded signal from its symbol
    /// DFTs (self.cs) and tones: the DFT phase of symbol k is
    /// theta - 2 pi t_k eps / sps2 + 2 pi ddf k T for a timing error of
    /// eps samples and a frequency error ddf; maximises the magnitude of
    /// the de-rotated sum, coherent over blocks of ~2.5 s. Returns
    /// (eps in baseband samples, ddf in Hz).
    fn refine_phase(&self, tn: &[u8]) -> (f32, f32) {
        let mode = self.cfg.mode;
        let ntones = mode.num_tones();
        let sps2 = self.sps2() as f64;
        let tsym = mode.symbol_time() as f64;
        let block = (2.5 / tsym) as usize;
        let d: Vec<C32> = tn
            .iter()
            .enumerate()
            .map(|(k, &t)| self.cs[k * ntones + t as usize])
            .collect();
        let metric = |eps: f64, ddf: f64| -> f64 {
            let mut total = 0.0f64;
            let mut acc = C32::default();
            for (k, (&t, &v)) in tn.iter().zip(&d).enumerate() {
                let (sn, cs) = sincos_cycles(t as f64 * eps / sps2 - ddf * k as f64 * tsym);
                acc += v * C32::new(cs, sn);
                if (k + 1) % block == 0 {
                    total += acc.norm2() as f64;
                    acc = C32::default();
                }
            }
            total + acc.norm2() as f64
        };
        let search = |f: &dyn Fn(f64) -> f64, lo: f64, hi: f64, n: usize| -> f64 {
            let st = (hi - lo) / (n - 1) as f64;
            let v: Vec<f64> = (0..n).map(|q| f(lo + q as f64 * st)).collect();
            let i = (0..n)
                .max_by(|&a, &b| v[a].partial_cmp(&v[b]).unwrap())
                .unwrap();
            let mut x = lo + i as f64 * st;
            if i > 0 && i + 1 < n {
                let den = v[i - 1] - 2.0 * v[i] + v[i + 1];
                if den < 0.0 {
                    x += (0.5 * (v[i - 1] - v[i + 1]) / den).clamp(-0.5, 0.5) * st;
                }
            }
            x
        };
        let fr = 0.05 * mode.tone_spacing() as f64; // +-0.3 Hz FT8
        let mut eps = search(&|e| metric(e, 0.0), -1.0, 1.0, 21);
        let ddf = search(&|f| metric(eps, f), -fr, fr, 21);
        eps = search(&|e| metric(e, ddf), eps - 0.1, eps + 0.1, 11);
        (eps as f32, ddf as f32)
    }

    /// Soft metrics, LDPC, CRC, unpack and SNR for one candidate's symbol
    /// matrix `cs` [symbol][tone].
    fn decode_symbols(&mut self, cs: &[C32], pass: u8, slot_time: i64) -> Option<(Decode, f64)> {
        let mode = self.cfg.mode;
        let sets: &[usize] = match mode {
            Mode::Ft8 => &[1, 2, 3],
            Mode::Ft4 => &[1, 2, 4],
        };
        let mut llrs: Vec<[f32; 174]> = Vec::with_capacity(sets.len());
        let mut result: Option<([u8; 174], bool, usize, usize)> = None;
        let mut osd_ratio = 0.0f32;
        for (si, &nsym) in sets.iter().enumerate() {
            let llr = bit_metrics(mode, cs, nsym);
            let t = Clock::now();
            let r = ldpc::bp_decode(&llr, self.cfg.ldpc_iterations);
            self.stats.t_bp += t.secs();
            self.stats.bp_runs += 1;
            if r.parity_errors == 0 && ldpc::check_crc(&r.codeword[..91]) {
                result = Some((r.codeword, false, nsym, si));
                llrs.push(llr);
                break;
            }
            llrs.push(llr);
        }
        if result.is_none() && self.cfg.osd_order > 0 {
            // OSD on the multi-symbol metrics (largest block first)
            let si = llrs.len() - 1;
            let t = Clock::now();
            let o = ldpc::osd_decode(&llrs[si], self.cfg.osd_order, self.cfg.osd_pairs);
            self.stats.t_osd += t.secs();
            self.stats.osd_runs += 1;
            if let Some(o) = o {
                let tot: f32 = llrs[si].iter().map(|v| v.abs()).sum();
                let ratio = o.distance / tot.max(1e-9);
                if o.hard_errors <= self.cfg.osd_max_hard_errors
                    && ratio <= self.cfg.osd_max_distance
                {
                    result = Some((o.codeword, true, sets[si], si));
                    osd_ratio = ratio;
                }
            }
        }
        let (cw, osd, nsym, si) = result?;
        if cw.iter().all(|&b| b == 0) {
            return None;
        }
        let mut payload: Payload = [0; PAYLOAD_BITS];
        payload.copy_from_slice(&cw[..PAYLOAD_BITS]);
        if mode == Mode::Ft4 {
            payload = ft4_scramble(&payload);
        }
        let message = unpack(&payload, &mut self.hashes)?;
        // OSD false decodes are mostly rare message types: be stricter there
        if osd
            && !matches!(message.fields.kind, MessageKind::Standard)
            && osd_ratio > 0.7 * self.cfg.osd_max_distance
        {
            return None;
        }
        let hard_errors = cw
            .iter()
            .zip(llrs[si].iter())
            .filter(|(&b, &l)| (l > 0.0) as u8 != b)
            .count();
        // SNR from the decoded tones
        let tn = tones(mode, &payload);
        let ntones = mode.num_tones();
        let (mut ps, mut pn, mut nn_) = (0f64, 0f64, 0usize);
        for (k, &t) in tn.iter().enumerate() {
            let row = &cs[k * ntones..(k + 1) * ntones];
            ps += row[t as usize].norm2() as f64;
            for (q, v) in row.iter().enumerate() {
                if (q as i32 - t as i32).abs() >= 2 {
                    pn += v.norm2() as f64;
                    nn_ += 1;
                }
            }
        }
        let pn = pn / nn_.max(1) as f64;
        let ps = ps / tn.len() as f64;
        let ratio = (ps / pn.max(1e-30) - 1.0).max(1e-3);
        let snr = (10.0 * ratio.log10() - 10.0 * (2500.0 * mode.symbol_time() as f64).log10()
            + snr_correction(mode)) as f32;
        Some((
            Decode {
                mode,
                slot_time,
                dt: 0.0,
                freq_hz: 0.0,
                snr_db: snr.max(-24.0).round(),
                message,
                payload: payload_to_bytes(&payload),
                crc_ok: true,
                hard_errors: hard_errors as u32,
                osd,
                nsym: nsym as u8,
                pass,
                sync: 0.0,
                suspect: osd && osd_ratio > 0.85 * self.cfg.osd_max_distance,
            },
            ps,
        ))
    }

    /// Subtracts a decoded signal from the audio: the complex amplitude of
    /// the known waveform is tracked with a moving average over two symbols.
    pub fn subtract(&self, x: &mut [f32], d: &Decode) {
        let mode = self.cfg.mode;
        let payload = crate::message::payload_from_bytes(&d.payload);
        let tn = tones(mode, &payload);
        let g = PhaseGen::new(mode, &tn, &self.pulse);
        let t_start = TX_START + d.dt; // first transmitted sample (FT4: ramp)
        let s0 = (t_start * SAMPLE_RATE).round() as isize;
        let frac = (t_start * SAMPLE_RATE) as f64 - s0 as f64;
        let n = g.len();
        let f0 = d.freq_hz as f64 / SAMPLE_RATE as f64; // cycles per sample
                                                        // The reference e^{j 2 pi phase} is generated per block of B samples
                                                        // from the exact phase at the block edges (the GFSK phase is
                                                        // practically linear over 2.7 ms) by phasor recursion.
        const B: usize = 32;
        let nblk = n.div_ceil(B);
        let phase_at = |i: usize| -> f64 {
            let i = i.min(n - 1);
            // sub-sample start: the waveform at time (i - frac) / fs
            let p0 = g.phase(i);
            let p1 = if i + 1 < n {
                g.phase(i + 1)
            } else {
                p0 + (p0 - g.phase(i - 1))
            };
            p0 - frac * (p1 - p0) + f0 * (i as f64 - frac)
        };
        let mut edge = Vec::with_capacity(nblk + 1);
        for blk in 0..=nblk {
            edge.push(phase_at(blk * B));
        }
        let block_ref = |blk: usize| -> (C32, C32) {
            let (s, c) = sincos_cycles(edge[blk]);
            let (s1, c1) = sincos_cycles((edge[blk + 1] - edge[blk]) / B as f64);
            (C32::new(c, s), C32::new(c1, s1))
        };
        // complex amplitude, averaged over +-1 symbol, on block centres
        let mut zb = vec![(0f64, 0f64, 0f64); nblk + 1]; // prefix sums (re, im, energy)
        let (mut sr, mut si, mut se) = (0f64, 0f64, 0f64);
        for blk in 0..nblk {
            let (mut r, step) = block_ref(blk);
            let (mut br, mut bi, mut be) = (0f32, 0f32, 0f32);
            for i in blk * B..((blk + 1) * B).min(n) {
                let j = s0 + i as isize;
                if j >= 0 && (j as usize) < x.len() {
                    let e = g.envelope(i);
                    let xv = x[j as usize] * e;
                    br += xv * r.re;
                    bi -= xv * r.im;
                    be += e * e;
                }
                r = r * step;
            }
            sr += br as f64;
            si += bi as f64;
            se += be as f64;
            zb[blk + 1] = (sr, si, se);
        }
        let w = mode.symbol_samples() / B;
        let amp: Vec<C32> = (0..nblk)
            .map(|blk| {
                let a = blk.saturating_sub(w);
                let b = (blk + w + 1).min(nblk);
                let e = zb[b].2 - zb[a].2;
                if e <= 1e-9 {
                    C32::default()
                } else {
                    C32::new(
                        ((zb[b].0 - zb[a].0) / e) as f32,
                        ((zb[b].1 - zb[a].1) / e) as f32,
                    )
                }
            })
            .collect();
        for blk in 0..nblk {
            let (mut r, step) = block_ref(blk);
            let a0 = amp[blk];
            let a1 = amp[(blk + 1).min(nblk - 1)];
            for (q, i) in (blk * B..((blk + 1) * B).min(n)).enumerate() {
                let j = s0 + i as isize;
                if j >= 0 && (j as usize) < x.len() {
                    // interpolate the amplitude between block centres
                    let fr = (q as f32 + 0.5) / B as f32 - 0.5;
                    let a = if fr >= 0.0 {
                        C32::new(a0.re + (a1.re - a0.re) * fr, a0.im + (a1.im - a0.im) * fr)
                    } else {
                        let am = amp[blk.saturating_sub(1)];
                        C32::new(a0.re + (a0.re - am.re) * fr, a0.im + (a0.im - am.im) * fr)
                    };
                    let e = g.envelope(i);
                    x[j as usize] -= 2.0 * e * (a.re * r.re - a.im * r.im);
                }
                r = r * step;
            }
        }
    }
}

/// Empirical correction of the SNR estimate (GFSK transitions etc.), dB.
fn snr_correction(mode: Mode) -> f64 {
    match mode {
        Mode::Ft8 => 0.0,
        Mode::Ft4 => 0.0,
    }
}

/// Soft bit metrics (log P1/P0, normalised) from blocks of `nsym` symbols
/// combined coherently.
fn bit_metrics(mode: Mode, cs: &[C32], nsym: usize) -> [f32; 174] {
    let ntones = mode.num_tones();
    let bps = mode.bits_per_symbol();
    let gray = mode.gray();
    let data = mode.data_symbols();
    let mut bm = [0f32; 174];
    let mut mags = vec![0f32; ntones.pow(nsym as u32)];
    let block = 29;
    let mut k = 0;
    while k < data.len() {
        let in_block = block - (k % block);
        let l = nsym.min(in_block);
        let ncomb = ntones.pow(l as u32);
        for (c, m) in mags.iter_mut().enumerate().take(ncomb) {
            let mut tn = [0usize; 4];
            let mut rest = c;
            for j in (0..l).rev() {
                tn[j] = gray[rest % ntones] as usize;
                rest /= ntones;
            }
            let mut acc = cs[data[k] * ntones + tn[0]];
            for j in 1..l {
                acc += cs[data[k + j] * ntones + tn[j]];
            }
            *m = acc.abs();
        }
        let nbits = l * bps;
        for b in 0..nbits {
            let mask = 1usize << (nbits - 1 - b);
            let (mut m1, mut m0) = (f32::MIN, f32::MIN);
            for (c, &m) in mags.iter().enumerate().take(ncomb) {
                if c & mask != 0 {
                    m1 = m1.max(m);
                } else {
                    m0 = m0.max(m);
                }
            }
            bm[k * bps + b] = m1 - m0;
        }
        k += l;
    }
    // normalise to unit standard deviation, scale (4.5, found by simulation; the BP check-node tanh saturates at +-5)
    let n = bm.len() as f32;
    let mean = bm.iter().sum::<f32>() / n;
    let var = bm.iter().map(|v| v * v).sum::<f32>() / n - mean * mean;
    let s = if var > 0.0 { 4.5 / var.sqrt() } else { 0.0 };
    for v in bm.iter_mut() {
        *v *= s;
    }
    bm
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sincos_accuracy() {
        for i in 0..1000 {
            let x = i as f64 * 0.01237 - 3.0;
            let (s, c) = sincos_cycles(x);
            assert!((s as f64 - (2.0 * PI * x).sin()).abs() < 1e-5);
            assert!((c as f64 - (2.0 * PI * x).cos()).abs() < 1e-5);
        }
    }
}
