//! A synthetic QO-100 narrowband transponder for the simulated nbiq core:
//! beacons, SSB voice-like signals, keyed CW and FT8 / FT4 over white noise, at
//! absolute frequencies (AD9363 RF / IF Hz) and levels in dBFS (0 dBFS = a
//! full-scale ADC tone, i.e. amplitude 16384 in the nbiq int16 samples at
//! the core's default gain 8).
//!
//! [`Generator`] makes the samples of one channel (centre, rate) in real
//! time order; every signal's envelope and pitch are functions of the
//! absolute time, so the overview and the user channels show the same
//! band. FT8 / FT4 signals are keyed in the UTC slots of the host's wall
//! clock (SystemTime), not of the band time, so that a decoder slotting
//! the audio by the system clock finds them where they belong.

use plutosat_ft8::wave::{gfsk_pulse, PhaseGen};
use std::f64::consts::PI;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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
    /// Frequency-shift keyed telegraphy (F1A, the QO-100 CW beacons): the
    /// carrier is always on, at `freq_hz` while the key is down and at
    /// `freq_hz + shift_hz` while it is up, sending `text` at `wpm`.
    Fsk { wpm: f64, text: String, shift_hz: f64 },
    /// FT8 / FT4 sending `text` (GFSK from plutosat-ft8's synthesizer; the
    /// signal's `freq_hz` is its tone 0) in the UTC slots k of the wall
    /// clock with k % `every` == `phase`, starting 0.5 s after the slot
    /// boundary as the modes prescribe.
    Ft8 { text: String, mode: plutosat_ft8::Mode, every: u32, phase: u32 },
    /// A recorded complex baseband signal (8 kHz, the analytic signal of
    /// USB audio: its 0 Hz is the signal's `freq_hz`), sent from band time
    /// 0 every `period_s` (once through, then silence): a RADE station.
    Wave { iq: Wave, period_s: f64 },
}

/// Samples of a [`Kind::Wave`] (compared by identity, shown by length).
#[derive(Clone)]
pub struct Wave(pub Arc<Vec<[f32; 2]>>);

impl std::fmt::Debug for Wave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wave({} samples)", self.0.len())
    }
}

impl PartialEq for Wave {
    fn eq(&self, o: &Wave) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

/// Sample rate of [`Kind::Wave`].
pub const WAVE_RATE: f64 = 8000.0;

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
        let fsk = |wpm: f64, t: &str| Kind::Fsk { wpm, text: t.into(), shift_hz: -400.0 };
        let ft = |mode, t: &str, every, phase| Kind::Ft8 { text: t.into(), mode, every, phase };
        use plutosat_ft8::Mode::{Ft4, Ft8};
        Band {
            noise_dbfs_hz: -128.0,
            signals: vec![
                // the beacons of AMSAT-DL's plan: CW (F1A, 400 Hz shift) at
                // 10489.500 and 10490.000 MHz, 400 bit/s BPSK at 10489.750 MHz
                s(10489.500, -78.0, fsk(20.0, "QO100 LOWER BEACON"), 1),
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
                s(10490.000, -78.0, fsk(20.0, "QO100 UPPER BEACON"), 13),
                // FT8 / FT4 at audio 1000, 1600, 2200 Hz of the USB dial
                // 10489.544 MHz (the background decoder's default): a CQ in
                // the even FT8 slots, an answer in the odd ones, an FT4 CQ in
                // every FT4 slot; SNR in 2500 Hz -1, -3, -4 dB
                s(10489.5450, -95.0, ft(Ft8, "CQ DL1SIM JO62", 2, 0), 14),
                s(10489.5456, -97.0, ft(Ft8, "DL1SIM G4SIM IO91", 2, 1), 15),
                s(10489.5462, -98.0, ft(Ft4, "CQ DL2SIM JO31", 1, 0), 16),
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

/// The data of a [`Kind::Bpsk`] signal with `seed`: symbol k (band time
/// k / baud .. (k + 1) / baud) is +1 (true) or -1 (false).
pub fn bpsk_symbol(seed: u64, k: i64) -> bool {
    hash(seed, k as u64) & 1 == 0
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
#[derive(Clone)]
enum Env {
    Carrier,
    Cw { unit_s: f64, units: Vec<bool> },
    Voice { pitch: f64, k: usize },
    Bpsk { baud: f64 },
    Fsk { unit_s: f64, units: Vec<bool>, shift: f64 },
    Ft8(Ft8Env),
}

/// A [`Kind::Wave`] signal in a generator.
struct WaveSig {
    iq: Arc<Vec<[f32; 2]>>,
    period_s: f64,
    amp: f64,
    /// Offset in the channel, Hz, and the carrier phasor.
    off: f64,
    ph: [f64; 2],
}

/// An FT8 / FT4 signal's keying and GFSK phase.
#[derive(Clone)]
struct Ft8Env {
    /// Phase (cycles) and envelope of one transmission at 12 kHz.
    gen: Arc<PhaseGen>,
    period: f64,
    every: i64,
    phase: i64,
    /// Unix time minus band time, s.
    unix_off: f64,
}

impl Ft8Env {
    fn new(mode: plutosat_ft8::Mode, text: &str, every: u32, phase: u32) -> Option<Ft8Env> {
        let (_, tones) = plutosat_ft8::encode(mode, text, &mut Default::default()).ok()?;
        let pulse = gfsk_pulse(mode.symbol_samples(), mode.bt() as f64);
        Some(Ft8Env {
            gen: Arc::new(PhaseGen::new(mode, &tones, &pulse)),
            period: mode.slot_time() as f64,
            every: every.max(1) as i64,
            phase: phase as i64,
            unix_off: 0.0,
        })
    }

    /// The 12 kHz sample of the transmission on the air at band time t.
    fn sample(&self, t: f64) -> Option<usize> {
        let u = t + self.unix_off;
        let k = (u / self.period).floor();
        if (k as i64).rem_euclid(self.every) != self.phase % self.every {
            return None;
        }
        let tau = u - k * self.period - plutosat_ft8::TX_START as f64;
        let i = (tau * plutosat_ft8::SAMPLE_RATE as f64).floor();
        (i >= 0.0 && (i as usize) < self.gen.len()).then_some(i as usize)
    }

    /// Frequency deviation from tone 0 at transmission sample i, Hz.
    fn dev_hz(&self, i: usize) -> f64 {
        let i = i.min(self.gen.len() - 2);
        (self.gen.phase(i + 1) - self.gen.phase(i)) * plutosat_ft8::SAMPLE_RATE as f64
    }
}

/// Unix time now, s.
fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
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
            Env::Carrier | Env::Bpsk { .. } | Env::Fsk { .. } => 1.0,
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
            Env::Ft8(f) => f.sample(t).map(|i| f.gen.envelope(i) as f64).unwrap_or(0.0),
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
            Env::Ft8(f) => (self.off + f.sample(t).map(|i| f.dev_hz(i)).unwrap_or(0.0), 1.0),
            Env::Fsk { unit_s, units, shift } => {
                let n = units.len() as f64;
                let u = (t / unit_s + self.seed as f64 * 7.0).rem_euclid(n) as usize;
                (self.off + if units[u.min(units.len() - 1)] { 0.0 } else { *shift }, 1.0)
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
    waves: Vec<WaveSig>,
    comps: Vec<Comp>,
    sigma: f64,
    /// Time of the next sample, s.
    t: f64,
    rng: u64,
    /// Fractional sample carried between calls.
    frac: f64,
    /// Unix time minus band time (FT8 keying), s.
    unix_off: f64,
    /// Follow the wall clock (steps of the system clock re-align the FT8
    /// keying); false: a fixed `unix_off` (tests).
    wall: bool,
    /// The simulated LNB's drift (every signal moves by its shift) and the
    /// LNB time at band time 0, s.
    lnb: Option<(Arc<crate::beacon::sim::SimLnb>, f64)>,
}

impl Generator {
    /// The channel centred at `centre_hz` with output rate `fout`; `t0`: the
    /// band time of its first sample, which is now (the FT8 / FT4 signals
    /// are keyed by the wall clock from there on).
    pub fn new(band: &Band, centre_hz: f64, fout: f64, t0: f64) -> Generator {
        let mut g = Self::with_clock(band, centre_hz, fout, t0, unix_now());
        g.wall = true;
        g
    }

    /// [`Generator::new`] with a fixed clock: band time `t0` is Unix time
    /// `unix_t0` (tests that run faster than real time).
    pub fn with_clock(band: &Band, centre_hz: f64, fout: f64, t0: f64, unix_t0: f64) -> Generator {
        let unix_off = unix_t0 - t0;
        let mut sigs = Vec::new();
        let mut comps = Vec::new();
        let mut waves = Vec::new();
        for s in &band.signals {
            let off = s.freq_hz - centre_hz;
            if let Kind::Wave { iq, period_s } = &s.kind {
                if off + 3000.0 < -0.45 * fout || off > 0.45 * fout || iq.0.is_empty() {
                    continue;
                }
                // level: the signal's mean power while it is on
                let p = iq.0.iter().map(|v| (v[0] as f64).powi(2) + (v[1] as f64).powi(2)).sum::<f64>() / iq.0.len() as f64;
                let amp = FS_AMP * 10f64.powf(s.level_dbfs / 20.0) / p.max(1e-20).sqrt();
                let w0 = 2.0 * PI * off * t0;
                waves.push(WaveSig { iq: iq.0.clone(), period_s: *period_s, amp, off, ph: [w0.cos(), w0.sin()] });
                continue;
            }
            let (env, width) = match &s.kind {
                Kind::Carrier => (Env::Carrier, 50.0),
                Kind::Cw { wpm, text } => (Env::Cw { unit_s: 1.2 / wpm, units: morse_units(text) }, 100.0),
                Kind::Voice { pitch } => (Env::Voice { pitch: *pitch, k: (2800.0 / (pitch * 0.88)) as usize }, 3000.0),
                Kind::Bpsk { baud } => (Env::Bpsk { baud: *baud }, 2.0 * baud),
                Kind::Fsk { wpm, text, shift_hz } => {
                    (Env::Fsk { unit_s: 1.2 / wpm, units: morse_units(text), shift: *shift_hz }, 2.0 * shift_hz.abs() + 100.0)
                }
                Kind::Ft8 { text, mode, every, phase } => match Ft8Env::new(*mode, text, *every, *phase) {
                    Some(f) => (Env::Ft8(Ft8Env { unix_off, ..f }), 2.0 * mode.num_tones() as f64 * mode.tone_spacing() as f64),
                    None => continue, // an unpackable text
                },
                Kind::Wave { .. } => unreachable!(),
            };
            // what the channel filter passes (partly passed signals: the
            // components beyond +-0.45 fout are silent)
            let (lo, hi) = if matches!(env, Env::Voice { .. } | Env::Ft8(_)) { (off, off + width) } else { (off - width / 2.0, off + width / 2.0) };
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
        Generator { fout, sigs, waves, comps, sigma: (var / 2.0).sqrt(), t: t0, rng: 0x1234_5678 ^ (centre_hz as u64), frac: 0.0, unix_off, wall: false, lnb: None }
    }

    /// The channel's centre moved by `delta_hz` (a FINC write of the nbiq
    /// core, which keeps the NCO phase): every signal's phase continues.
    /// Signals that come into the channel are not added (small moves only).
    pub fn retune(&mut self, delta_hz: f64) {
        for s in self.sigs.iter_mut() {
            s.off -= delta_hz;
        }
        for w in self.waves.iter_mut() {
            w.off -= delta_hz;
        }
    }

    /// Every signal shifted by the simulated LNB's drift: band time t is
    /// LNB time t + `lnb_t0`.
    pub fn with_lnb(mut self, lnb: Arc<crate::beacon::sim::SimLnb>, lnb_t0: f64) -> Generator {
        self.lnb = (!lnb.is_zero()).then_some((lnb, lnb_t0));
        self
    }

    /// The wall clock was stepped (by more than 50 ms against the band
    /// time): the FT8 / FT4 keying follows it.
    fn follow_wall_clock(&mut self) {
        let off = unix_now() - self.t;
        if (off - self.unix_off).abs() > 0.05 {
            self.unix_off = off;
            for s in self.sigs.iter_mut() {
                if let Env::Ft8(f) = &mut s.env {
                    f.unix_off = off;
                }
            }
        }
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

    /// Band time of the next sample, s.
    pub fn time(&self) -> f64 {
        self.t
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
        // the LNB shift at the start and the end of the call, linear in between
        let (t_a, t_b) = (self.t, self.t + n as f64 / self.fout);
        let (sh_a, sh_b) = match &self.lnb {
            Some((l, t0)) => (l.shift_at(t_a + t0), l.shift_at(t_b + t0)),
            None => (0.0, 0.0),
        };
        while left > 0 {
            let m = left.min(sub);
            let t1 = self.t + m as f64 / self.fout;
            let shift = if t_b > t_a { sh_a + (sh_b - sh_a) * (self.t - t_a) / (t_b - t_a) } else { sh_a };
            for a in acc[..m].iter_mut() {
                *a = [0.0, 0.0];
            }
            for ci in 0..self.comps.len() {
                let (si, h) = (self.comps[ci].sig, self.comps[ci].h);
                let s = &self.sigs[si];
                let (f, w) = s.comp(h, self.t);
                let f = f + shift;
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
            for w in self.waves.iter_mut() {
                let n = w.iq.len() as f64;
                let ws = 2.0 * PI * (w.off + shift) / self.fout;
                let step = [ws.cos(), ws.sin()];
                for (k, o) in acc[..m].iter_mut().enumerate() {
                    let t = self.t + k as f64 / self.fout;
                    let x = t.rem_euclid(w.period_s) * WAVE_RATE;
                    if x < n - 1.0 {
                        let (i0, fr) = (x.floor() as usize, x - x.floor());
                        let (a, b) = (w.iq[i0], w.iq[i0 + 1]);
                        let re = (a[0] as f64 * (1.0 - fr) + b[0] as f64 * fr) * w.amp;
                        let im = (a[1] as f64 * (1.0 - fr) + b[1] as f64 * fr) * w.amp;
                        o[0] += re * w.ph[0] - im * w.ph[1];
                        o[1] += re * w.ph[1] + im * w.ph[0];
                    }
                    w.ph = [w.ph[0] * step[0] - w.ph[1] * step[1], w.ph[0] * step[1] + w.ph[1] * step[0]];
                }
                let g = 1.0 / (w.ph[0] * w.ph[0] + w.ph[1] * w.ph[1]).sqrt();
                w.ph = [w.ph[0] * g, w.ph[1] * g];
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
        if self.wall {
            self.follow_wall_clock();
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
        assert_eq!(g.sigs.len(), 16);
        assert!(voice_norm(150.0) > 0.0);
    }

    /// The real part of 15 s (FT4: 7.5 s) of a 12 kS/s channel centred on
    /// the FT8 dial from Unix time `t0` (USB audio, in effect).
    fn slot_audio(t0: f64, secs: f64) -> Vec<f32> {
        let b = Band::qo100(9750e6);
        let mut g = Generator::with_clock(&b, 739.544e6, 12000.0, 100.0, t0);
        let mut v = Vec::new();
        g.generate((secs * 12000.0) as usize, &mut v);
        v.chunks(2).map(|c| c[0] as f32).collect()
    }

    #[test]
    fn ft8_keyed_by_the_wall_clock_and_decodable() {
        use plutosat_ft8::{Decoder, DecoderConfig, Mode};
        let t0 = 1_762_250_400.0; // a slot boundary, even FT8 slot (k = 117483360)
        assert_eq!((t0 / 15.0) as i64 % 2, 0);
        // the keying: on from 0.5 s to 0.5 + 12.64 s of the even slots, off in the odd ones
        let b = Band::qo100(9750e6);
        let g = Generator::with_clock(&b, 739.544e6, 12000.0, 0.0, t0);
        let cq = g.sigs.iter().find(|s| (s.off - 1000.0).abs() < 1e-3).unwrap();
        for (t, on) in [(0.4, 0.0), (0.6, 1.0), (13.0, 1.0), (13.2, 0.0), (15.6, 0.0), (30.6, 1.0)] {
            assert_eq!(cq.gate(t), on, "t = {t}");
        }
        let mut d = Decoder::new(DecoderConfig::new(Mode::Ft8));
        let texts = |ds: &[plutosat_ft8::Decode]| ds.iter().map(|d| (d.message.text.clone(), d.freq_hz.round() as i32, d.dt)).collect::<Vec<_>>();
        let r = d.decode(&slot_audio(t0, 15.0), 0);
        let t = texts(&r);
        assert!(t.iter().any(|(m, f, dt)| m == "CQ DL1SIM JO62" && (*f - 1000).abs() <= 1 && dt.abs() < 0.05), "{t:?}");
        assert!(!t.iter().any(|(m, ..)| m.contains("G4SIM")), "{t:?}");
        let r = d.decode(&slot_audio(t0 + 15.0, 15.0), 0);
        let t = texts(&r);
        assert!(t.iter().any(|(m, f, _)| m == "DL1SIM G4SIM IO91" && (*f - 1600).abs() <= 1), "{t:?}");
        let mut d4 = Decoder::new(DecoderConfig::new(Mode::Ft4));
        let r = d4.decode(&slot_audio(t0 + 7.5, 7.5), 0);
        let t = texts(&r);
        assert!(t.iter().any(|(m, f, _)| m == "CQ DL2SIM JO31" && (*f - 2200).abs() <= 1), "{t:?}");
        // SNR: -1 dB in 2500 Hz minus 3 dB (the real part takes the noise of both sides)
        let snr = d.decode(&slot_audio(t0, 15.0), 0).iter().find(|d| d.message.text == "CQ DL1SIM JO62").unwrap().snr_db;
        assert!((-7.0..=-1.0).contains(&snr), "{snr}");
    }
}
