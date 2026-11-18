//! The beacon's frequency estimator: averaged periodograms of a 48 kS/s
//! nbiq channel with a peak search and an interpolated peak.
//!
//! The beacons are keyed or modulated, so the estimator works on power
//! spectra averaged over about a second, which do not care when a carrier
//! is keyed or which data a PSK beacon sends:
//!
//! * [`Modulation::Carrier`]: an unmodulated or on-off keyed (A1A) carrier:
//!   the spectral line itself;
//! * [`Modulation::Fsk`]: frequency-shift keyed telegraphy (F1A, the
//!   QO-100 CW beacons): the nominal tone and the one `shift_hz` from it
//!   are both lines; their powers are added (a template of two lines), so
//!   the estimate does not depend on the keying's duty cycle, and the two
//!   interpolated line frequencies are averaged, weighted by their power;
//! * [`Modulation::Bpsk`]: the 400 bit/s BPSK beacon has no carrier line;
//!   the squared signal has one at twice the offset (squaring removes the
//!   +-1 data), whose half is the estimate.
//!
//! Two analysers, chosen by the tracker ([`super::Tracker`]):
//!
//! * search ([`Analyzer::search`]): the whole channel at 48 kS/s, 8192-point
//!   Hann frames (5.9 Hz bins), averaged for `search_avg_s`, the peak within
//!   +-`search_hz` of the channel centre: finds the beacon within about a
//!   bin;
//! * track ([`Analyzer::track`]): mixed down by the predicted offset
//!   (phase-continuous NCO), low-pass filtered (128-tap windowed sinc) and
//!   decimated by 8 to 6 kS/s, 2048-point Hann frames zero-padded to 4096
//!   (1.46 Hz grid), averaged for `avg_s`, the peak within +-`track_hz` of
//!   the prediction, interpolated by a parabola through the logarithm of
//!   the three highest bins (a Gaussian fit: with the Hann window and the
//!   zero padding its bias is below 0.02 bin).
//!
//! The SNR is the template's averaged power over the median bin (the noise
//! floor) of the analysed span, in dB per bin.

use crate::spectrum::Fft;
use std::f64::consts::PI;

/// The input rate (a user channel of the nbiq core).
pub const FS: f64 = 48000.0;
/// Track: decimation, frame and transform length.
pub const TRACK_DECIM: usize = 8;
pub const TRACK_N: usize = 2048;
pub const TRACK_PAD: usize = 2;
/// Search: frame length (no decimation, no padding).
pub const SEARCH_N: usize = 8192;
/// Track low-pass filter taps.
const FIR_TAPS: usize = 128;

/// What the beacon sends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Modulation {
    Carrier,
    /// The other tone is at the nominal frequency + `shift_hz`.
    Fsk { shift_hz: f64 },
    Bpsk,
}

/// One measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct Meas {
    /// The beacon's frequency relative to the channel centre, Hz.
    pub freq_hz: f64,
    /// Template power over the noise floor, dB per bin of the analyser.
    pub snr_db: f64,
    /// Input sample index of the middle of the averaging window.
    pub mid: u64,
    /// From the search analyser.
    pub coarse: bool,
}

/// One analyser (search or track): mixer, optional decimating low-pass
/// filter, frames, averaged power spectrum.
pub struct Analyzer {
    modulation: Modulation,
    decim: usize,
    n: usize,
    pad: usize,
    fir: Vec<f32>,
    /// Mixed input waiting for the filter (the oldest first) and the read
    /// position of the next output.
    hist: Vec<[f32; 2]>,
    /// Mixer: frequency removed from the input (Hz), its phasor and step.
    mix_hz: f64,
    ph: [f64; 2],
    step: [f64; 2],
    frame: Vec<[f32; 2]>,
    win: Vec<f32>,
    fft: Fft,
    buf: Vec<[f32; 2]>,
    acc: Vec<f64>,
    frames: usize,
    frames_per_meas: usize,
    /// Half-width of the span searched around `mix_hz`, Hz.
    range_hz: f64,
    /// Input samples consumed, and the index where the window began.
    pos: u64,
    start: u64,
    coarse: bool,
}

impl Analyzer {
    fn new(modulation: Modulation, decim: usize, n: usize, pad: usize, avg_s: f64, range_hz: f64, coarse: bool) -> Analyzer {
        let fs = FS / decim as f64;
        let frame_s = n as f64 / fs;
        let win: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (2.0 * PI * (i as f64 + 0.5) / n as f64).cos()) as f32).collect();
        let fir = if decim > 1 { lowpass(FIR_TAPS, 0.4 * fs / FS) } else { Vec::new() };
        Analyzer {
            modulation,
            decim,
            n,
            pad,
            fir,
            hist: Vec::with_capacity(4 * FIR_TAPS),
            mix_hz: 0.0,
            ph: [1.0, 0.0],
            step: [1.0, 0.0],
            frame: Vec::with_capacity(n),
            win,
            fft: Fft::new(n * pad),
            buf: vec![[0.0; 2]; n * pad],
            acc: vec![0.0; n * pad],
            frames: 0,
            frames_per_meas: ((avg_s / frame_s).round() as usize).max(1),
            range_hz,
            pos: 0,
            start: 0,
            coarse,
        }
    }

    /// The whole channel, no decimation, `avg_s` per measurement, the peak
    /// within +-`range_hz`.
    pub fn search(modulation: Modulation, avg_s: f64, range_hz: f64) -> Analyzer {
        Self::new(modulation, 1, SEARCH_N, 1, avg_s, range_hz, true)
    }

    /// Around a predicted offset (`set_mix`), decimated to 6 kS/s.
    pub fn track(modulation: Modulation, avg_s: f64, range_hz: f64) -> Analyzer {
        Self::new(modulation, TRACK_DECIM, TRACK_N, TRACK_PAD, avg_s, range_hz, false)
    }

    /// The analyser's bin width, Hz (after the zero padding).
    pub fn bin_hz(&self) -> f64 {
        FS / self.decim as f64 / (self.n * self.pad) as f64
    }

    /// Seconds of input per measurement.
    pub fn window_s(&self) -> f64 {
        (self.frames_per_meas * self.n * self.decim) as f64 / FS
    }

    pub fn mix_hz(&self) -> f64 {
        self.mix_hz
    }

    /// Centre the analysis on `hz` (relative to the channel centre); starts
    /// a new averaging window. The mixer stays phase-continuous.
    pub fn set_mix(&mut self, hz: f64) {
        self.mix_hz = hz;
        let w = -2.0 * PI * hz / FS;
        self.step = [w.cos(), w.sin()];
        self.restart();
    }

    /// Drop the window collected so far (a gap in the input).
    pub fn restart(&mut self) {
        self.frame.clear();
        self.acc.iter_mut().for_each(|a| *a = 0.0);
        self.frames = 0;
        self.start = self.pos;
    }

    /// Input samples consumed.
    pub fn pos(&self) -> u64 {
        self.pos
    }

    /// `n` input samples are missing (a ring overrun).
    pub fn skip(&mut self, n: u64) {
        self.pos += n;
        self.hist.clear();
        self.restart();
    }

    /// Feed samples; returns the measurements completed meanwhile (one per
    /// `avg_s`).
    pub fn feed(&mut self, x: &[[f32; 2]], out: &mut Vec<Meas>) {
        for &v in x {
            self.pos += 1;
            let v = if self.mix_hz != 0.0 {
                let (c, s) = (self.ph[0] as f32, self.ph[1] as f32);
                let p = self.ph;
                self.ph = [p[0] * self.step[0] - p[1] * self.step[1], p[0] * self.step[1] + p[1] * self.step[0]];
                [v[0] * c - v[1] * s, v[0] * s + v[1] * c]
            } else {
                v
            };
            if self.pos.is_multiple_of(4096) {
                let g = 1.0 / (self.ph[0] * self.ph[0] + self.ph[1] * self.ph[1]).sqrt();
                self.ph = [self.ph[0] * g, self.ph[1] * g];
            }
            if self.decim == 1 {
                self.push(v, out);
                continue;
            }
            self.hist.push(v);
            if self.hist.len() >= FIR_TAPS && (self.hist.len() - FIR_TAPS).is_multiple_of(self.decim) {
                let h = &self.hist[self.hist.len() - FIR_TAPS..];
                let (mut i, mut q) = (0.0f32, 0.0f32);
                for (a, b) in h.iter().zip(&self.fir) {
                    i += a[0] * b;
                    q += a[1] * b;
                }
                self.push([i, q], out);
            }
            if self.hist.len() >= 3 * FIR_TAPS + self.decim {
                // drop a multiple of decim samples, keeping at least FIR_TAPS:
                // the output phase stays the same
                let cut = self.hist.len() - FIR_TAPS;
                self.hist.drain(..cut - cut % self.decim);
            }
        }
    }

    fn push(&mut self, v: [f32; 2], out: &mut Vec<Meas>) {
        self.frame.push(v);
        if self.frame.len() < self.n {
            return;
        }
        let m = self.n * self.pad;
        for (k, b) in self.buf.iter_mut().enumerate() {
            *b = if k < self.n {
                let x = self.frame[k];
                let x = if self.modulation == Modulation::Bpsk { [x[0] * x[0] - x[1] * x[1], 2.0 * x[0] * x[1]] } else { x };
                [x[0] * self.win[k], x[1] * self.win[k]]
            } else {
                [0.0, 0.0]
            };
        }
        self.fft.run(&mut self.buf);
        for k in 0..m {
            let v = self.buf[(k + m / 2) % m];
            self.acc[k] += (v[0] as f64).powi(2) + (v[1] as f64).powi(2);
        }
        self.frame.clear();
        self.frames += 1;
        if self.frames >= self.frames_per_meas {
            if let Some(r) = self.measure() {
                out.push(r);
            }
            let p = self.pos;
            self.restart();
            self.start = p;
        }
    }

    /// Peak of the averaged spectrum.
    fn measure(&self) -> Option<Meas> {
        let m = self.n * self.pad;
        let bin = self.bin_hz();
        // the line is at f (carrier, FSK) or 2 f (BPSK, squared)
        let mult = if self.modulation == Modulation::Bpsk { 2.0 } else { 1.0 };
        let shift = match self.modulation {
            Modulation::Fsk { shift_hz } => (shift_hz / bin).round() as isize,
            _ => 0,
        };
        let half = (m / 2) as isize;
        let lim = ((self.range_hz * mult / bin).floor() as isize).min(half - 2 - shift.abs());
        let p = |k: isize| -> f64 { self.acc[(k + half).clamp(0, m as isize - 1) as usize] };
        let score = |k: isize| if shift != 0 { p(k) + p(k + shift) } else { p(k) };
        let mut best = (f64::MIN, 0isize);
        for k in -lim..=lim {
            let s = score(k);
            if s > best.0 {
                best = (s, k);
            }
        }
        let k = best.1;
        let mut sorted = self.acc.to_vec();
        let mid = sorted.len() / 2;
        let noise = *sorted.select_nth_unstable_by(mid, f64::total_cmp).1;
        if !(noise > 0.0 && best.0 > 0.0) {
            return None;
        }
        let interp = |k: isize| -> f64 {
            let (a, b, c) = (p(k - 1).max(1e-300).ln(), p(k).max(1e-300).ln(), p(k + 1).max(1e-300).ln());
            let d = a - 2.0 * b + c;
            let o = if d < 0.0 { 0.5 * (a - c) / d } else { 0.0 };
            k as f64 + o.clamp(-0.5, 0.5)
        };
        let f1 = interp(k) * bin;
        let f = if shift != 0 {
            let (w1, w2) = (p(k), p(k + shift));
            let Modulation::Fsk { shift_hz } = self.modulation else { unreachable!() };
            let f2 = interp(k + shift) * bin - shift_hz;
            (w1 * f1 + w2 * f2) / (w1 + w2)
        } else {
            f1
        };
        let tones = if shift != 0 { 2.0 } else { 1.0 };
        Some(Meas {
            freq_hz: self.mix_hz + f / mult,
            snr_db: 10.0 * (best.0 / (noise * tones)).log10(),
            mid: (self.start + self.pos) / 2,
            coarse: self.coarse,
        })
    }
}

/// Windowed-sinc (Blackman) low-pass, cutoff `fc` (relative to the input
/// rate), unity gain at DC.
fn lowpass(taps: usize, fc: f64) -> Vec<f32> {
    let c = (taps - 1) as f64 / 2.0;
    let h: Vec<f64> = (0..taps)
        .map(|i| {
            let x = i as f64 - c;
            let s = if x == 0.0 { 2.0 * fc } else { (2.0 * PI * fc * x).sin() / (PI * x) };
            let w = 0.42 - 0.5 * (2.0 * PI * i as f64 / (taps - 1) as f64).cos() + 0.08 * (4.0 * PI * i as f64 / (taps - 1) as f64).cos();
            s * w
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter().map(|v| (v / sum) as f32).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::nb::band::{Band, Generator, Kind, Signal};

    /// `secs` of a 48 kS/s channel centred at 0 carrying `kind` at `f` Hz,
    /// `level` dBFS, over noise of `noise` dBFS/Hz.
    pub fn channel(kind: Kind, f: f64, level: f64, noise: f64, secs: f64) -> Vec<[f32; 2]> {
        let band = Band { noise_dbfs_hz: noise, signals: vec![Signal { freq_hz: f, level_dbfs: level, kind, seed: 7 }] };
        let mut g = Generator::with_clock(&band, 0.0, FS, 0.0, 1.0e9);
        let mut v = Vec::new();
        g.generate((secs * FS) as usize, &mut v);
        v.chunks_exact(2).map(|c| [c[0] as f32, c[1] as f32]).collect()
    }

    pub fn fsk() -> Kind {
        Kind::Fsk { wpm: 20.0, text: "QO100 BEACON".into(), shift_hz: -400.0 }
    }

    fn run(a: &mut Analyzer, x: &[[f32; 2]]) -> Vec<Meas> {
        let mut out = Vec::new();
        for c in x.chunks(480) {
            a.feed(c, &mut out);
        }
        out
    }

    #[test]
    fn search_finds_the_beacon_within_a_bin() {
        for (kind, m) in [
            (Kind::Carrier, Modulation::Carrier),
            (Kind::Cw { wpm: 20.0, text: "QO100 LOWER BEACON".into() }, Modulation::Carrier),
            (fsk(), Modulation::Fsk { shift_hz: -400.0 }),
            (Kind::Bpsk { baud: 400.0 }, Modulation::Bpsk),
        ] {
            for f in [-9000.0, -2345.6, 0.0, 777.7, 8500.0] {
                let x = channel(kind.clone(), f, -80.0, -128.0, 2.2);
                let mut a = Analyzer::search(m, 2.0, 10000.0);
                let r = run(&mut a, &x);
                assert_eq!(r.len(), 1, "{kind:?}");
                let e = r[0].freq_hz - f;
                assert!(e.abs() < 3.0, "{kind:?} at {f}: error {e:.2} Hz, SNR {:.1}", r[0].snr_db);
                assert!(r[0].snr_db > 15.0, "{kind:?}: SNR {:.1}", r[0].snr_db);
            }
        }
    }

    #[test]
    fn track_is_precise_for_every_beacon_kind() {
        for (kind, m, level, tol) in [
            (Kind::Carrier, Modulation::Carrier, -80.0, 0.05),
            (Kind::Cw { wpm: 20.0, text: "QO100 LOWER BEACON".into() }, Modulation::Carrier, -80.0, 0.2),
            (fsk(), Modulation::Fsk { shift_hz: -400.0 }, -80.0, 0.2),
            (Kind::Bpsk { baud: 400.0 }, Modulation::Bpsk, -80.0, 0.2),
            // weak: about 10 dB SNR in 2.5 kHz
            (Kind::Bpsk { baud: 400.0 }, Modulation::Bpsk, -84.0, 0.5),
            (fsk(), Modulation::Fsk { shift_hz: -400.0 }, -90.0, 0.5),
        ] {
            let mut worst: f64 = 0.0;
            for f in [-4321.37, -12.3, 0.0, 0.31, 1234.56, 6000.9] {
                let x = channel(kind.clone(), f, level, -128.0, 5.2);
                let mut a = Analyzer::track(m, 1.0, 200.0);
                // predicted 40 Hz off: the window still holds it
                a.set_mix(f + 40.0);
                let r = run(&mut a, &x);
                assert!(r.len() >= 4, "{kind:?}: {} measurements", r.len());
                for z in &r[1..] {
                    worst = worst.max((z.freq_hz - f).abs());
                }
            }
            assert!(worst < tol, "{kind:?} at {level} dBFS: worst error {worst:.3} Hz (tolerance {tol})");
        }
    }

    #[test]
    fn track_follows_drift_at_the_window_middle() {
        // 2 Hz/s: the measurement is the frequency at the middle of its window
        let band = Band { noise_dbfs_hz: -128.0, signals: vec![Signal { freq_hz: 500.0, level_dbfs: -80.0, kind: Kind::Bpsk { baud: 400.0 }, seed: 3 }] };
        let lnb = std::sync::Arc::new(crate::beacon::sim::SimLnb::new(0.0, 2.0, 0.0, 1));
        let mut g = Generator::with_clock(&band, 0.0, FS, 0.0, 1.0e9).with_lnb(lnb.clone(), 0.0);
        let mut v = Vec::new();
        g.generate((10.0 * FS) as usize, &mut v);
        let x: Vec<[f32; 2]> = v.chunks_exact(2).map(|c| [c[0] as f32, c[1] as f32]).collect();
        let mut a = Analyzer::track(Modulation::Bpsk, 1.0, 200.0);
        a.set_mix(505.0);
        for z in &run(&mut a, &x)[1..] {
            let t = z.mid as f64 / FS;
            let want = 500.0 + lnb.shift_at(t);
            assert!((z.freq_hz - want).abs() < 0.3, "t {t:.2}: {:.3} vs {want:.3}", z.freq_hz);
        }
    }

    #[test]
    fn no_beacon_no_snr() {
        let x = channel(Kind::Carrier, 0.0, -200.0, -128.0, 2.2);
        let mut a = Analyzer::search(Modulation::Bpsk, 2.0, 10000.0);
        let r = run(&mut a, &x);
        assert!(r[0].snr_db < 8.0, "noise only: {:.1} dB", r[0].snr_db);
        let mut a = Analyzer::track(Modulation::Carrier, 1.0, 200.0);
        let r = run(&mut a, &x);
        assert!(r.iter().all(|z| z.snr_db < 8.0), "{r:?}");
    }
}
