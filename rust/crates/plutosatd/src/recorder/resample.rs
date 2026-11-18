//! 12 kHz -> 8 kHz (up 2, down 3): the narrowband audio to the recorder's
//! rate. Windowed-sinc (Kaiser, beta 8) prototype at 24 kHz, cutoff
//! 3.6 kHz, 96 taps; delay 47.5 / 3 samples at 8 kHz.

const L: usize = 2;
const M: usize = 3;
const TAPS: usize = 96;

pub struct Resampler12k8k {
    /// h[p][k]: phase p's taps.
    h: [[f32; TAPS / L]; L],
    hist: Vec<f32>,
    /// Output position modulo L in units of input samples x L.
    phase: usize,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut s, mut t) = (1.0, 1.0);
    for k in 1..40 {
        t *= (x / (2.0 * k as f64)).powi(2);
        s += t;
    }
    s
}

impl Default for Resampler12k8k {
    fn default() -> Self {
        Self::new()
    }
}

impl Resampler12k8k {
    pub fn new() -> Resampler12k8k {
        let mut h = [[0f32; TAPS / L]; L];
        let fc = 3600.0 / 24000.0;
        let beta = 8.0;
        let c = (TAPS - 1) as f64 / 2.0;
        for i in 0..TAPS {
            let t = i as f64 - c;
            let sinc = if t == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
            let w = 2.0 * i as f64 / (TAPS - 1) as f64 - 1.0;
            let v = sinc * bessel_i0(beta * (1.0 - w * w).max(0.0).sqrt()) / bessel_i0(beta) * L as f64;
            h[i % L][i / L] = v as f32;
        }
        Resampler12k8k { h, hist: vec![0.0; TAPS / L], phase: 0 }
    }

    /// Resample `x` (12 kHz), appending to `out` (8 kHz).
    pub fn process(&mut self, x: &[i16], out: &mut Vec<i16>) {
        let nt = TAPS / L;
        for &v in x {
            self.hist.rotate_left(1);
            self.hist[nt - 1] = v as f32;
            while self.phase < L {
                let h = &self.h[self.phase];
                let mut acc = 0f32;
                for k in 0..nt {
                    acc += h[k] * self.hist[nt - 1 - k];
                }
                let s = acc.round().clamp(-32768.0, 32767.0);
                out.push(s as i16);
                self.phase += M;
            }
            self.phase -= L;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_audio_and_rate_is_two_thirds() {
        let mut r = Resampler12k8k::new();
        let f = 1000.0;
        let x: Vec<i16> = (0..12000).map(|i| (10000.0 * (2.0 * std::f64::consts::PI * f * i as f64 / 12000.0).sin()) as i16).collect();
        let mut y = Vec::new();
        for c in x.chunks(357) {
            r.process(c, &mut y);
        }
        assert_eq!(y.len(), 8000);
        let rms = (y[200..].iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / (y.len() - 200) as f64).sqrt();
        assert!((rms / (10000.0 / 2f64.sqrt()) - 1.0).abs() < 0.01, "rms {rms}");
        // a 5 kHz tone (above the 4 kHz Nyquist) is stopped
        let mut r = Resampler12k8k::new();
        let x: Vec<i16> = (0..12000).map(|i| (10000.0 * (2.0 * std::f64::consts::PI * 5000.0 * i as f64 / 12000.0).sin()) as i16).collect();
        let mut y = Vec::new();
        r.process(&x, &mut y);
        let rms = (y[200..].iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / (y.len() - 200) as f64).sqrt();
        assert!(rms < 10000.0 * 0.01, "alias rms {rms}");
    }
}
