//! A synthetic QO-100 narrowband transponder for the simulated nbiq core:
//! beacons, SSB voice-like signals and keyed CW over white noise, at
//! absolute frequencies (AD9363 RF / IF Hz) and levels in dBFS (0 dBFS = a
//! full-scale ADC tone, i.e. amplitude 16384 in the nbiq int16 samples at
//! the core's default gain 8).
//!
//! [`Generator`] makes the samples of one channel (centre, rate) in real
//! time order; every signal's envelope and pitch are functions of the
//! absolute time, so the overview and the user channels show the same
//! band.

use std::f64::consts::PI;

/// Amplitude of a 0 dBFS tone in the nbiq samples (gain 8).
pub const FS_AMP: f64 = 16384.0;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Unmodulated carrier.
    Carrier,
    /// On-off keyed carrier sending `text` in Morse at `wpm`, then a pause.
    Cw { wpm: f64, text: String },
    /// USB voice-like signal: harmonics of a gliding pitch (Hz) with
    /// formants, syllables and talk spurts.
    Voice { pitch: f64 },
    /// BPSK with half-sine pulses at `baud` (a PSK beacon).
    Bpsk { baud: f64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    /// Carrier (CW, beacons) or suppressed-carrier (USB) frequency, Hz.
    pub freq_hz: f64,
    /// Total power, dBFS.
    pub level_dbfs: f64,
    pub kind: Kind,
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub signals: Vec<Signal>,
    /// White noise density, dBFS/Hz.
    pub noise_dbfs_hz: f64,
}

impl Band {
    /// A lively band for `plutosatd --sim`: QO-100 NB, 10489.500 ..
    /// 10490.000 MHz, at the IF of a 9750 MHz LNB (739.5 .. 740.0 MHz).
    pub fn qo100(lnb_lo_hz: f64) -> Band {
        let f = |mhz: f64| mhz * 1e6 - lnb_lo_hz;
        let s = |mhz, level, kind, seed| Signal { freq_hz: f(mhz), level_dbfs: level, kind, seed };
        let cw = |wpm: f64, t: &str| Kind::Cw { wpm, text: t.into() };
        Band {
            noise_dbfs_hz: -128.0,
            signals: vec![
                s(10489.505, -78.0, cw(20.0, "QO100 LOWER BEACON"), 1),
                s(10489.525, -88.0, cw(22.0, "CQ CQ DE DL1ABC DL1ABC K"), 2),
                s(10489.5395, -94.0, cw(16.0, "M0XYZ DE F4ABC UR 599 TU"), 3),
                s(10489.553, -85.0, cw(26.0, "TEST G4ABC G4ABC"), 4),
                s(10489.581, -97.0, cw(18.0, "EA4XYZ DE ON4ABC 73"), 5),
                s(10489.620, -84.0, Kind::Voice { pitch: 120.0 }, 6),
                s(10489.665, -76.0, Kind::Voice { pitch: 185.0 }, 7),
                s(10489.705, -88.0, Kind::Voice { pitch: 140.0 }, 8),
                s(10489.750, -80.0, Kind::Bpsk { baud: 400.0 }, 9),
                s(10489.800, -79.0, Kind::Voice { pitch: 210.0 }, 10),
                s(10489.855, -86.0, Kind::Voice { pitch: 110.0 }, 11),
                s(10489.930, -91.0, Kind::Voice { pitch: 160.0 }, 12),
                s(10489.995, -78.0, cw(20.0, "QO100 UPPER BEACON"), 13),
            ],
        }
    }

    /// One carrier over (nearly) no noise: tests.
    pub fn tone(freq_hz: f64, level_dbfs: f64) -> Band {
        Band { noise_dbfs_hz: -170.0, signals: vec![Signal { freq_hz, level_dbfs, kind: Kind::Carrier, seed: 0 }] }
    }
}

/// splitmix64 hash: deterministic pseudo-random numbers of (seed, index).
fn hash(seed: u64, i: u64) -> u64 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_add(0x632B_E59B_D9B4_E019);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit(seed: u64, i: u64) -> f64 {
    (hash(seed, i) >> 11) as f64 / (1u64 << 53) as f64
}

const MORSE: &[(char, &str)] = &[
    ('A', ".-"),
    ('B', "-..."),
    ('C', "-.-."),
    ('D', "-.."),
    ('E', "."),
    ('F', "..-."),
    ('G', "--."),
    ('H', "...."),
    ('I', ".."),
    ('J', ".---"),
    ('K', "-.-"),
    ('L', ".-.."),
    ('M', "--"),
    ('N', "-."),
    ('O', "---"),
    ('P', ".--."),
    ('Q', "--.-"),
    ('R', ".-."),
    ('S', "..."),
    ('T', "-"),
    ('U', "..-"),
    ('V', "...-"),
    ('W', ".--"),
    ('X', "-..-"),
    ('Y', "-.--"),
    ('Z', "--.."),
    ('0', "-----"),
    ('1', ".----"),
    ('2', "..---"),
    ('3', "...--"),
    ('4', "....-"),
    ('5', "....."),
    ('6', "-...."),
    ('7', "--..."),
    ('8', "---.."),
    ('9', "----."),
    ('/', "-..-."),
];

/// Key state per Morse unit (dit), with a 7-unit word gap and a 14-unit
/// pause at the end.
pub fn morse_units(text: &str) -> Vec<bool> {
    let mut v = Vec::new();
    for w in text.split_whitespace() {
        for c in w.chars() {
            if let Some((_, code)) = MORSE.iter().find(|(m, _)| *m == c.to_ascii_uppercase()) {
                for e in code.chars() {
                    let n = if e == '-' { 3 } else { 1 };
                    v.extend(std::iter::repeat_n(true, n));
                    v.push(false);
                }
                v.extend([false, false]); // letter gap 3
            }
        }
        v.extend([false; 4]); // word gap 7
    }
    v.extend([false; 14]);
    v
}

/// Envelope state of one signal.
#[derive(Debug, Clone)]
enum Env {
    Carrier,
    Cw { unit_s: f64, units: Vec<bool> },
    Voice { pitch: f64, k: usize },
    Bpsk { baud: f64 },
}

/// One phasor of the generator.
#[derive(Debug, Clone)]
struct Comp {
    sig: usize,
    /// Harmonic number (voice), 0 otherwise.
    h: usize,
    ph: [f64; 2],
    amp: f64,
}

struct Sig {
    off: f64,
    amp: f64,
    env: Env,
    seed: u64,
}

impl Sig {
    /// Amplitude factor of the whole signal at time t (CW keying, talk spurts,
    /// syllables).
    fn gate(&self, t: f64) -> f64 {
        match &self.env {
            Env::Carrier | Env::Bpsk { .. } => 1.0,
            Env::Cw { unit_s, units } => {
                // the key averaged over 5 ms: soft edges
                let n = units.len() as f64;
                let mut a = 0.0;
                for d in [-2.0e-3, -1.0e-3, 0.0, 1.0e-3, 2.0e-3] {
                    let u = ((t + d) / unit_s + self.seed as f64 * 7.0).rem_euclid(n) as usize;
                    a += units[u.min(units.len() - 1)] as u8 as f64;
                }
                a / 5.0
            }
            Env::Voice { .. } => {
                // talk spurts of 6 s (75 % of them), syllables at ~4 Hz
                let seg = ((t + self.seed as f64 * 1.7) / 6.0).floor() as i64 as u64;
                if hash(self.seed, seg).is_multiple_of(4) {
                    return 0.0;
                }
                let ts = t * 4.2 + self.seed as f64 * 0.37;
                let syl = ts.floor() as i64 as u64;
                let frac = ts - ts.floor();
                let a = 0.25 + 0.75 * unit(self.seed ^ 0xA5, syl);
                a * (PI * frac).sin().max(0.0).sqrt()
            }
        }
    }

    /// Frequency offset and relative amplitude of component `h` at time t.
    fn comp(&self, h: usize, t: f64) -> (f64, f64) {
        match &self.env {
            Env::Voice { pitch, .. } => {
                let p = pitch * (1.0 + 0.12 * (2.0 * PI * 0.45 * t + self.seed as f64).sin());
                let f = h as f64 * p;
                if !(250.0..=2800.0).contains(&f) {
                    return (self.off + f, 0.0);
                }
                let g = |c: f64, w: f64| (-((f - c) / w).powi(2)).exp();
                (self.off + f, g(600.0, 300.0) + 0.5 * g(1500.0, 400.0) + 0.25 * g(2400.0, 300.0) + 0.04)
            }
            _ => (self.off, 1.0),
        }
    }

    fn pulse(&self, t: f64) -> f64 {
        if let Env::Bpsk { baud } = self.env {
            let s = t * baud;
            let k = s.floor() as i64 as u64;
            let sign = if hash(self.seed, k) & 1 == 0 { 1.0 } else { -1.0 };
            sign * (PI * (s - s.floor())).sin()
        } else {
            1.0
        }
    }
}

/// Sub-block length in seconds: envelopes and voice pitch are updated at
/// this rate and interpolated linearly in between.
const SUB_S: f64 = 0.25e-3;

/// Sample generator of one channel.
pub struct Generator {
    fout: f64,
    sigs: Vec<Sig>,
    comps: Vec<Comp>,
    sigma: f64,
    /// Time of the next sample, s.
    t: f64,
    rng: u64,
    /// Fractional sample carried between calls.
    frac: f64,
}

impl Generator {
    /// The channel centred at `centre_hz` with output rate `fout`; `t0`: the
    /// band time of its first sample.
    pub fn new(band: &Band, centre_hz: f64, fout: f64, t0: f64) -> Generator {
        let mut sigs = Vec::new();
        let mut comps = Vec::new();
        for s in &band.signals {
            let off = s.freq_hz - centre_hz;
            let (env, width) = match &s.kind {
                Kind::Carrier => (Env::Carrier, 50.0),
                Kind::Cw { wpm, text } => (Env::Cw { unit_s: 1.2 / wpm, units: morse_units(text) }, 100.0),
                Kind::Voice { pitch } => (Env::Voice { pitch: *pitch, k: (2800.0 / (pitch * 0.88)) as usize }, 3000.0),
                Kind::Bpsk { baud } => (Env::Bpsk { baud: *baud }, 2.0 * baud),
            };
            // what the channel filter passes (partly passed signals: the
            // components beyond +-0.45 fout are silent)
            let (lo, hi) = if matches!(env, Env::Voice { .. }) { (off, off + width) } else { (off - width / 2.0, off + width / 2.0) };
            if hi < -0.45 * fout || lo > 0.45 * fout {
                continue;
            }
            let k = match env {
                Env::Voice { k, .. } => k,
                _ => 0,
            };
            let si = sigs.len();
            let norm = if let Kind::Voice { pitch } = s.kind { voice_norm(pitch) } else { 1.0 };
            let amp = FS_AMP * 10f64.powf(s.level_dbfs / 20.0) * norm;
            sigs.push(Sig { off, amp, env, seed: s.seed });
            let hs: Vec<usize> = if k == 0 { vec![0] } else { (1..=k).collect() };
            for h in hs {
                let p = unit(s.seed, 1000 + h as u64) * 2.0 * PI;
                let sg = &sigs[si];
                let (f, w) = sg.comp(h, t0);
                let w = if f.abs() < 0.45 * fout { w } else { 0.0 };
                comps.push(Comp { sig: si, h, ph: [p.cos(), p.sin()], amp: sg.amp * w * sg.gate(t0) });
            }
        }
        // white noise: variance per complex sample = density x rate
        let var = FS_AMP * FS_AMP * 10f64.powf(band.noise_dbfs_hz / 10.0) * fout;
        Generator { fout, sigs, comps, sigma: (var / 2.0).sqrt(), t: t0, rng: 0x1234_5678 ^ (centre_hz as u64), frac: 0.0 }
    }

    fn noise(&mut self) -> f64 {
        // sum of four uniforms: close enough to Gaussian, unit variance
        let mut s = 0.0;
        for _ in 0..4 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            s += (self.rng >> 11) as f64 / (1u64 << 53) as f64;
        }
        (s - 2.0) * 3f64.sqrt()
    }

    /// The samples the channel produces in `dt` seconds (fractions carried).
    pub fn samples_for(&mut self, dt: f64) -> usize {
        let x = dt * self.fout + self.frac;
        let n = x.floor();
        self.frac = x - n;
        n as usize
    }

    /// Append `n` samples as interleaved int16 I, Q.
    pub fn generate(&mut self, n: usize, out: &mut Vec<i16>) {
        let sub = ((SUB_S * self.fout).round() as usize).max(1);
        let mut acc = vec![[0.0f64; 2]; sub];
        let mut left = n;
        while left > 0 {
            let m = left.min(sub);
            let t1 = self.t + m as f64 / self.fout;
            for a in acc[..m].iter_mut() {
                *a = [0.0, 0.0];
            }
            for ci in 0..self.comps.len() {
                let (si, h) = (self.comps[ci].sig, self.comps[ci].h);
                let s = &self.sigs[si];
                let (f, w) = s.comp(h, self.t);
                let w = if f.abs() < 0.45 * self.fout { w } else { 0.0 };
                let a1 = s.amp * w * s.gate(t1);
                let a0 = self.comps[ci].amp;
                let wstep = 2.0 * PI * f / self.fout;
                let step = [wstep.cos(), wstep.sin()];
                let bpsk = matches!(s.env, Env::Bpsk { .. });
                let c = &mut self.comps[ci];
                let da = (a1 - a0) / m as f64;
                let mut a = a0;
                for (k, o) in acc[..m].iter_mut().enumerate() {
                    let p = if bpsk { self.sigs[si].pulse(self.t + k as f64 / self.fout) } else { 1.0 };
                    o[0] += a * p * c.ph[0];
                    o[1] += a * p * c.ph[1];
                    c.ph = [c.ph[0] * step[0] - c.ph[1] * step[1], c.ph[0] * step[1] + c.ph[1] * step[0]];
                    a += da;
                }
                let g = 1.0 / (c.ph[0] * c.ph[0] + c.ph[1] * c.ph[1]).sqrt();
                c.ph = [c.ph[0] * g, c.ph[1] * g];
                c.amp = a1;
            }
            for a in acc[..m].iter() {
                let i = a[0] + self.sigma * self.noise();
                let q = a[1] + self.sigma * self.noise();
                out.push(i.round().clamp(-32768.0, 32767.0) as i16);
                out.push(q.round().clamp(-32768.0, 32767.0) as i16);
            }
            self.t = t1;
            left -= m;
        }
    }
}

/// Normalisation of the voice harmonics: the formant weights are scaled so
/// that the sum of the squared weights is about 1 (done once per pitch).
pub fn voice_norm(pitch: f64) -> f64 {
    let k = (2800.0 / (pitch * 0.88)) as usize;
    let s = Sig { off: 0.0, amp: 1.0, env: Env::Voice { pitch, k }, seed: 0 };
    let e: f64 = (1..=k).map(|h| s.comp(h, 0.0).1.powi(2)).sum();
    1.0 / e.max(1e-9).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn morse() {
        let u = morse_units("E T");
        assert_eq!(&u[..2], &[true, false]);
        assert!(u.iter().filter(|x| **x).count() == 4);
    }

    #[test]
    fn tone_level_and_frequency() {
        let b = Band::tone(1000.0, -20.0);
        let mut g = Generator::new(&b, 0.0, 48000.0, 0.0);
        let mut v = Vec::new();
        g.generate(4800, &mut v);
        // amplitude
        let p: f64 = v.chunks(2).map(|c| (c[0] as f64).powi(2) + (c[1] as f64).powi(2)).sum::<f64>() / 4800.0;
        let db = 10.0 * (p / (FS_AMP * FS_AMP)).log10();
        assert!((db + 20.0).abs() < 0.1, "{db}");
        // phase advance per sample = 2 pi 1000 / 48000
        let a0 = (v[1] as f64).atan2(v[0] as f64);
        let a1 = (v[3] as f64).atan2(v[2] as f64);
        let d = (a1 - a0).rem_euclid(2.0 * PI);
        assert!((d - 2.0 * PI * 1000.0 / 48000.0).abs() < 1e-3, "{d}");
    }

    #[test]
    fn band_is_selected_by_the_channel() {
        let b = Band::qo100(9750e6);
        let g = Generator::new(&b, 739.75e6, 48e3, 0.0);
        assert_eq!(g.sigs.len(), 1, "only the PSK beacon within +-21.6 kHz");
        let g = Generator::new(&b, 739.75e6, 600e3, 0.0);
        assert_eq!(g.sigs.len(), 13);
        assert!(voice_norm(150.0) > 0.0);
    }
}
