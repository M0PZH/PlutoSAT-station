//! Modes, channel symbols (tones) and GFSK waveform synthesis, plus a test
//! signal generator (several signals in white Gaussian noise at a given
//! SNR in 2500 Hz, with time and frequency offsets and drift).

use crate::constants::{FT4_COSTAS, FT4_GRAY, FT4_XOR, FT8_COSTAS, FT8_GRAY};
use crate::ldpc;
use crate::message::{Payload, PAYLOAD_BITS};
use std::f64::consts::PI;

/// Audio sample rate of the decoder and the synthesiser.
pub const SAMPLE_RATE: f32 = 12000.0;
/// Nominal start of a transmission after the slot boundary, s.
pub const TX_START: f32 = 0.5;

/// FT8 or FT4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Ft8,
    Ft4,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Ft8 => "FT8",
            Mode::Ft4 => "FT4",
        }
    }
    /// Samples per symbol at 12 kHz.
    pub fn symbol_samples(self) -> usize {
        match self {
            Mode::Ft8 => 1920,
            Mode::Ft4 => 576,
        }
    }
    /// Symbol duration, s.
    pub fn symbol_time(self) -> f32 {
        self.symbol_samples() as f32 / SAMPLE_RATE
    }
    /// Tone spacing = symbol rate, Hz.
    pub fn tone_spacing(self) -> f32 {
        SAMPLE_RATE / self.symbol_samples() as f32
    }
    pub fn num_tones(self) -> usize {
        match self {
            Mode::Ft8 => 8,
            Mode::Ft4 => 4,
        }
    }
    pub fn bits_per_symbol(self) -> usize {
        match self {
            Mode::Ft8 => 3,
            Mode::Ft4 => 2,
        }
    }
    /// Channel symbols (sync + data; FT4's two ramp symbols not counted).
    pub fn num_symbols(self) -> usize {
        match self {
            Mode::Ft8 => 79,
            Mode::Ft4 => 103,
        }
    }
    /// Slot length, s.
    pub fn slot_time(self) -> f32 {
        match self {
            Mode::Ft8 => 15.0,
            Mode::Ft4 => 7.5,
        }
    }
    /// Slot length in samples at 12 kHz.
    pub fn slot_samples(self) -> usize {
        match self {
            Mode::Ft8 => 180_000,
            Mode::Ft4 => 90_000,
        }
    }
    /// GFSK bandwidth-time product.
    pub fn bt(self) -> f32 {
        match self {
            Mode::Ft8 => 2.0,
            Mode::Ft4 => 1.0,
        }
    }
    /// Ramp symbols before the first channel symbol (FT4: 1).
    pub fn lead_symbols(self) -> usize {
        match self {
            Mode::Ft8 => 0,
            Mode::Ft4 => 1,
        }
    }
    /// Sync groups: (first channel symbol, Costas tones).
    pub fn sync_groups(self) -> Vec<(usize, &'static [u8])> {
        match self {
            Mode::Ft8 => vec![
                (0, &FT8_COSTAS[..]),
                (36, &FT8_COSTAS[..]),
                (72, &FT8_COSTAS[..]),
            ],
            Mode::Ft4 => vec![
                (0, &FT4_COSTAS[0][..]),
                (33, &FT4_COSTAS[1][..]),
                (66, &FT4_COSTAS[2][..]),
                (99, &FT4_COSTAS[3][..]),
            ],
        }
    }
    /// Channel symbol index of each data symbol, in bit order.
    pub fn data_symbols(self) -> Vec<usize> {
        match self {
            Mode::Ft8 => (7..36).chain(43..72).collect(),
            Mode::Ft4 => (4..33).chain(37..66).chain(70..99).collect(),
        }
    }
    pub fn gray(self) -> &'static [u8] {
        match self {
            Mode::Ft8 => &FT8_GRAY,
            Mode::Ft4 => &FT4_GRAY,
        }
    }
    /// Duration of the whole transmission (FT4 with its ramp symbols), s.
    pub fn tx_duration(self) -> f32 {
        (self.num_symbols() + 2 * self.lead_symbols()) as f32 * self.symbol_time()
    }
}

impl std::str::FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Mode, String> {
        match s.to_ascii_lowercase().as_str() {
            "ft8" => Ok(Mode::Ft8),
            "ft4" => Ok(Mode::Ft4),
            _ => Err(format!("unknown mode '{s}' (ft8, ft4)")),
        }
    }
}

/// FT4 scrambling of the payload (its own inverse).
pub fn ft4_scramble(p: &Payload) -> Payload {
    let mut q = *p;
    for (i, b) in q.iter_mut().enumerate() {
        *b ^= (FT4_XOR[i / 8] >> (7 - i % 8)) & 1;
    }
    q
}

/// 174-bit codeword of a payload (FT4: of the scrambled payload).
pub fn codeword(mode: Mode, payload: &Payload) -> [u8; 174] {
    let p = if mode == Mode::Ft4 {
        ft4_scramble(payload)
    } else {
        *payload
    };
    ldpc::encode(&ldpc::add_crc(&p[..PAYLOAD_BITS]))
}

/// Channel symbols (tones 0..7 / 0..3) of a payload.
pub fn tones(mode: Mode, payload: &Payload) -> Vec<u8> {
    let cw = codeword(mode, payload);
    tones_from_codeword(mode, &cw)
}

/// Channel symbols of a codeword.
pub fn tones_from_codeword(mode: Mode, cw: &[u8; 174]) -> Vec<u8> {
    let mut t = vec![0u8; mode.num_symbols()];
    for (start, costas) in mode.sync_groups() {
        t[start..start + costas.len()].copy_from_slice(costas);
    }
    let bps = mode.bits_per_symbol();
    let gray = mode.gray();
    for (k, &s) in mode.data_symbols().iter().enumerate() {
        let mut v = 0usize;
        for b in 0..bps {
            v = (v << 1) | cw[bps * k + b] as usize;
        }
        t[s] = gray[v];
    }
    t
}

fn erf(x: f64) -> f64 {
    // Abramowitz & Stegun 7.1.26, |error| < 1.5e-7
    let s = x.signum();
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    s * y
}

/// GFSK frequency pulse over 3 symbols (`3 * nsps` samples), unit area
/// per symbol (sum = nsps).
pub fn gfsk_pulse(nsps: usize, bt: f64) -> Vec<f32> {
    let k = PI * (2.0 / 2f64.ln()).sqrt();
    (0..3 * nsps)
        .map(|i| {
            let t = i as f64 / nsps as f64 - 1.5;
            (0.5 * (erf(k * bt * (t + 0.5)) - erf(k * bt * (t - 0.5)))) as f32
        })
        .collect()
}

/// Instantaneous phase of a transmission in cycles, one value per sample
/// at `fs`, starting with the first transmitted sample (FT4: the ramp
/// symbol), and the amplitude envelope (ramps). `f0` is the tone-0
/// frequency; it changes linearly by `drift_hz` over the transmission.
pub fn phase_track(
    mode: Mode,
    tones: &[u8],
    f0: f64,
    drift_hz: f64,
    fs: f64,
) -> (Vec<f64>, Vec<f32>) {
    let nsps = (mode.symbol_time() as f64 * fs).round() as usize;
    let pulse = gfsk_pulse(nsps, mode.bt() as f64);
    phase_track_with(mode, tones, f0, drift_hz, fs, &pulse)
}

/// [`phase_track`] with a precomputed [`gfsk_pulse`] for this rate.
pub fn phase_track_with(
    mode: Mode,
    tones: &[u8],
    f0: f64,
    drift_hz: f64,
    fs: f64,
    pulse: &[f32],
) -> (Vec<f64>, Vec<f32>) {
    let nsps = (mode.symbol_time() as f64 * fs).round() as usize;
    assert_eq!(pulse.len(), 3 * nsps);
    let nsym = tones.len();
    // frequency deviation in tones, with one dummy symbol on each side
    let mut dev = vec![0f32; (nsym + 2) * nsps];
    for (k, &t) in tones.iter().enumerate() {
        for (j, &p) in pulse.iter().enumerate() {
            dev[k * nsps + j] += t as f32 * p;
        }
    }
    for j in 0..2 * nsps {
        dev[j] += tones[0] as f32 * pulse[j + nsps];
        dev[nsym * nsps + j] += tones[nsym - 1] as f32 * pulse[j];
    }
    let lead = mode.lead_symbols();
    // FT8: the channel symbols only; FT4: plus a ramp symbol on each side
    let (first, len) = if lead == 0 {
        (nsps, nsym * nsps)
    } else {
        (0, (nsym + 2) * nsps)
    };
    let baud = fs / nsps as f64;
    let inv_fs = 1.0 / fs;
    let inv_len = 1.0 / len as f64;
    let mut ph = Vec::with_capacity(len);
    let mut acc = 0f64;
    for i in 0..len {
        ph.push(acc);
        let mut f = f0 + dev[first + i] as f64 * baud;
        if drift_hz != 0.0 {
            f += drift_hz * (i as f64 * inv_len - 0.5);
        }
        acc += f * inv_fs;
        if acc > 1e6 {
            acc -= 1e6; // keep precision; whole cycles do not matter
        }
    }
    let mut env = vec![1f32; len];
    let nramp = if lead == 0 { nsps / 8 } else { nsps };
    for i in 0..nramp {
        let e = (0.5 * (1.0 - (PI * i as f64 / nramp as f64).cos())) as f32;
        env[i] = e;
        env[len - 1 - i] = e;
    }
    (ph, env)
}

/// Random-access version of [`phase_track`] at 12 kHz with f0 = 0: the
/// GFSK phase (cycles) and envelope at any sample of the transmission,
/// from the integrated pulse (three table look-ups per sample).
pub struct PhaseGen {
    nsps: usize,
    first: usize,
    len: usize,
    nramp: usize,
    /// integrated pulse, cycles, 3 nsps + 1 entries
    cum: Vec<f32>,
    /// extended tone sequence (dummy symbol on each side) and its prefix sums
    e: Vec<u8>,
    prefix: Vec<u32>,
    phi_first: f64,
}

impl PhaseGen {
    pub fn new(mode: Mode, tones: &[u8], pulse: &[f32]) -> PhaseGen {
        let nsps = mode.symbol_samples();
        assert_eq!(pulse.len(), 3 * nsps);
        let mut cum = Vec::with_capacity(3 * nsps + 1);
        let mut acc = 0f64;
        cum.push(0.0);
        for &p in pulse {
            acc += p as f64 / nsps as f64;
            cum.push(acc as f32);
        }
        let nsym = tones.len();
        let mut e = Vec::with_capacity(nsym + 2);
        e.push(tones[0]);
        e.extend_from_slice(tones);
        e.push(tones[nsym - 1]);
        let mut prefix = vec![0u32; e.len() + 1];
        for (m, &t) in e.iter().enumerate() {
            prefix[m + 1] = prefix[m] + t as u32;
        }
        let lead = mode.lead_symbols();
        let (first, len) = if lead == 0 {
            (nsps, nsym * nsps)
        } else {
            (0, (nsym + 2) * nsps)
        };
        let nramp = if lead == 0 { nsps / 8 } else { nsps };
        let mut g = PhaseGen {
            nsps,
            first,
            len,
            nramp,
            cum,
            e,
            prefix,
            phi_first: 0.0,
        };
        g.phi_first = g.phi_dev(first);
        g
    }

    /// Number of samples of the transmission.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn p(&self, w: isize) -> f64 {
        if w <= 0 {
            0.0
        } else if w as usize >= self.cum.len() {
            1.0
        } else {
            self.cum[w as usize] as f64
        }
    }

    /// Accumulated deviation phase (cycles) at index u of the extended
    /// (dummy-padded) deviation array.
    fn phi_dev(&self, u: usize) -> f64 {
        let n = self.nsps as isize;
        let u = u as isize;
        // pulse of e_m starts at (m - 1) * nsps; fully passed if u >= (m + 2) nsps
        let m_full = (u / n - 2).clamp(-1, self.e.len() as isize - 1); // e_0..=m_full are complete
        let mut phi = if m_full >= 1 {
            (self.prefix[m_full as usize + 1] - self.prefix[1]) as f64
        } else {
            0.0
        };
        // e_0 (truncated pulse starting at -nsps): contributes P(u + n) - P(n)
        phi += self.e[0] as f64 * (self.p(u + n) - self.p(n));
        let lo = (m_full + 1).max(1);
        let hi = (u / n + 1).min(self.e.len() as isize - 1);
        for m in lo..=hi {
            phi += self.e[m as usize] as f64 * self.p(u - (m - 1) * n);
        }
        phi
    }

    /// Deviation phase (cycles, f0 = 0) at transmission sample i, as
    /// [`phase_track`] gives it.
    pub fn phase(&self, i: usize) -> f64 {
        self.phi_dev(self.first + i) - self.phi_first
    }

    /// Envelope (ramps) at transmission sample i.
    pub fn envelope(&self, i: usize) -> f32 {
        let d = i.min(self.len - 1 - i.min(self.len - 1));
        if d >= self.nramp {
            1.0
        } else {
            (0.5 * (1.0 - (PI * d as f64 / self.nramp as f64).cos())) as f32
        }
    }
}

/// Real waveform of a transmission with peak amplitude `amp`.
pub fn synthesize(mode: Mode, tones: &[u8], f0: f32, amp: f32) -> Vec<f32> {
    let (ph, env) = phase_track(mode, tones, f0 as f64, 0.0, SAMPLE_RATE as f64);
    ph.iter()
        .zip(&env)
        .map(|(&p, &e)| amp * e * (2.0 * PI * p).sin() as f32)
        .collect()
}

/// A small, fast, reproducible PRNG (xorshift64*), with Gaussian deviates.
#[derive(Debug, Clone)]
pub struct Rng {
    s: u64,
    spare: Option<f64>,
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng {
            s: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            spare: None,
        }
    }
    pub fn next_u64(&mut self) -> u64 {
        self.s ^= self.s >> 12;
        self.s ^= self.s << 25;
        self.s ^= self.s >> 27;
        self.s.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in (0, 1).
    pub fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    pub fn gauss(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        let u1 = self.uniform();
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        self.spare = Some(r * (2.0 * PI * u2).sin());
        r * (2.0 * PI * u2).cos()
    }
}

/// One signal of a generated test slot.
#[derive(Debug, Clone, PartialEq)]
pub struct TestSignal {
    pub mode: Mode,
    pub payload: Payload,
    /// Tone-0 frequency, Hz.
    pub freq_hz: f32,
    /// Start relative to the nominal 0.5 s, s.
    pub dt: f32,
    /// SNR in 2500 Hz (relative to unit-variance noise), dB.
    pub snr_db: f32,
    /// Linear frequency change over the transmission, Hz.
    pub drift_hz: f32,
}

/// Amplitude of a sine with the given SNR in 2500 Hz against white noise
/// of unit variance at 12 kHz.
pub fn snr_to_amplitude(snr_db: f32) -> f32 {
    (2.0 * 2500.0 / (SAMPLE_RATE as f64 / 2.0) * 10f64.powf(snr_db as f64 / 10.0)).sqrt() as f32
}

/// A slot of audio (12 kHz, `mode.slot_samples()` long) with the given
/// signals, plus white Gaussian noise of unit variance if `noise`.
pub fn generate_slot(mode: Mode, signals: &[TestSignal], noise: bool, seed: u64) -> Vec<f32> {
    let n = mode.slot_samples();
    let mut x = vec![0f32; n];
    let mut rng = Rng::new(seed);
    for s in signals {
        let t = tones(s.mode, &s.payload);
        let (ph, env) = phase_track(
            s.mode,
            &t,
            s.freq_hz as f64,
            s.drift_hz as f64,
            SAMPLE_RATE as f64,
        );
        let amp = snr_to_amplitude(s.snr_db);
        let theta = rng.uniform();
        let start = ((TX_START + s.dt) * SAMPLE_RATE).round() as isize;
        for (i, (&p, &e)) in ph.iter().zip(&env).enumerate() {
            let j = start + i as isize;
            if j >= 0 && (j as usize) < n {
                x[j as usize] += amp * e * (2.0 * PI * (p + theta)).sin() as f32;
            }
        }
    }
    if noise {
        for v in x.iter_mut() {
            *v += rng.gauss() as f32;
        }
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_has_unit_area() {
        let p = gfsk_pulse(1920, 2.0);
        let s: f32 = p.iter().sum();
        assert!((s / 1920.0 - 1.0).abs() < 1e-3);
    }

    #[test]
    fn phase_gen_matches_track() {
        for mode in [Mode::Ft8, Mode::Ft4] {
            let mut rng = Rng::new(3);
            let t: Vec<u8> = (0..mode.num_symbols())
                .map(|_| (rng.next_u64() % mode.num_tones() as u64) as u8)
                .collect();
            let pulse = gfsk_pulse(mode.symbol_samples(), mode.bt() as f64);
            let (ph, env) = phase_track(mode, &t, 0.0, 0.0, SAMPLE_RATE as f64);
            let g = PhaseGen::new(mode, &t, &pulse);
            assert_eq!(g.len(), ph.len());
            for i in (0..ph.len()).step_by(97).chain([ph.len() - 1]) {
                assert!(
                    (g.phase(i) - ph[i]).abs() < 1e-3,
                    "{mode:?} i={i} {} {}",
                    g.phase(i),
                    ph[i]
                );
                assert!((g.envelope(i) - env[i]).abs() < 1e-3, "{mode:?} env i={i}");
            }
        }
    }

    #[test]
    fn tone_layout() {
        let p = [0u8; 77];
        let t = tones(Mode::Ft8, &p);
        assert_eq!(t.len(), 79);
        assert_eq!(&t[0..7], &FT8_COSTAS);
        assert_eq!(&t[36..43], &FT8_COSTAS);
        assert_eq!(&t[72..79], &FT8_COSTAS);
        let t = tones(Mode::Ft4, &p);
        assert_eq!(t.len(), 103);
        assert_eq!(&t[99..103], &FT4_COSTAS[3]);
    }
}
