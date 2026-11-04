//! Minimal WAV (RIFF PCM 16-bit / IEEE float 32-bit) reading and 16-bit
//! writing, and a windowed-sinc resampler to bring other rates to 12 kHz.

use std::f64::consts::PI;

/// Mono samples (first channel) scaled to +-32768 full scale, and the rate.
pub fn read_wav(bytes: &[u8]) -> Result<(Vec<f32>, u32), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let u16_at = |p: usize| u16::from_le_bytes([bytes[p], bytes[p + 1]]);
    let u32_at =
        |p: usize| u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
    let mut pos = 12;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = u32_at(pos + 4) as usize;
        let body = pos + 8;
        let end = (body + len).min(bytes.len());
        if id == b"fmt " && len >= 16 {
            fmt = Some((
                u16_at(body),
                u16_at(body + 2),
                u32_at(body + 4),
                u16_at(body + 14),
            ));
        } else if id == b"data" {
            let (format, channels, rate, bits) = fmt.ok_or("data before fmt chunk")?;
            let ch = channels.max(1) as usize;
            let d = &bytes[body..end];
            let out = match (format, bits) {
                (1, 16) | (0xfffe, 16) => d
                    .chunks_exact(2 * ch)
                    .map(|f| i16::from_le_bytes([f[0], f[1]]) as f32)
                    .collect(),
                (3, 32) | (0xfffe, 32) => d
                    .chunks_exact(4 * ch)
                    .map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]]) * 32768.0)
                    .collect(),
                _ => return Err(format!("unsupported WAV format {format}, {bits} bits")),
            };
            return Ok((out, rate));
        }
        pos = body + len + (len & 1);
    }
    Err("no data chunk".into())
}

/// 16-bit mono WAV file contents.
pub fn write_wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let n = samples.len();
    let mut v = Vec::with_capacity(44 + 2 * n);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&((36 + 2 * n) as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&((2 * n) as u32).to_le_bytes());
    for &s in samples {
        v.extend_from_slice(&(s.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    v
}

fn bessel_i0(x: f64) -> f64 {
    let mut s = 1.0;
    let mut t = 1.0;
    for k in 1..50 {
        t *= (x / (2.0 * k as f64)).powi(2);
        s += t;
        if t < 1e-12 * s {
            break;
        }
    }
    s
}

/// Resamples `x` from `fs_in` to `fs_out` with a Kaiser-windowed sinc
/// (passband to 0.45 of the lower rate, about 70 dB stopband).
pub fn resample(x: &[f32], fs_in: f64, fs_out: f64) -> Vec<f32> {
    if (fs_in - fs_out).abs() < 1e-9 {
        return x.to_vec();
    }
    let fc = 0.45 * fs_in.min(fs_out); // cutoff, Hz
    let half_width = (8.0 * fs_in / fs_in.min(fs_out)).ceil() as isize; // input samples each side
    let beta = 7.0;
    let i0b = bessel_i0(beta);
    let ratio = fs_in / fs_out;
    let nout = ((x.len() as f64) / ratio).floor() as usize;
    let g = 2.0 * fc / fs_in;
    let mut out = Vec::with_capacity(nout);
    for n in 0..nout {
        let t = n as f64 * ratio;
        let c = t.floor() as isize;
        let mut acc = 0.0f64;
        for k in c - half_width + 1..=c + half_width {
            if k < 0 || k as usize >= x.len() {
                continue;
            }
            let d = t - k as f64;
            let u = d / half_width as f64;
            if u.abs() >= 1.0 {
                continue;
            }
            let w = bessel_i0(beta * (1.0 - u * u).sqrt()) / i0b;
            let a = PI * g * d;
            let s = if a.abs() < 1e-12 { 1.0 } else { a.sin() / a };
            acc += x[k as usize] as f64 * g * s * w;
        }
        out.push(acc as f32);
    }
    out
}

/// Faster decimation by an integer factor (e.g. 48 kHz -> 12 kHz: 4)
/// with a precomputed windowed-sinc low-pass.
pub fn decimate(x: &[f32], factor: usize) -> Vec<f32> {
    if factor <= 1 {
        return x.to_vec();
    }
    let half = 8 * factor;
    let beta = 7.0;
    let i0b = bessel_i0(beta);
    let g = 0.9 / factor as f64; // 2 * fc / fs_in with fc = 0.45 fs_out
    let taps: Vec<f32> = (-(half as isize)..=half as isize)
        .map(|k| {
            let u = k as f64 / (half + 1) as f64;
            let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / i0b;
            let a = PI * g * k as f64;
            let s = if k == 0 { 1.0 } else { a.sin() / a };
            (g * s * w) as f32
        })
        .collect();
    let n = x.len() / factor;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let c = (i * factor) as isize;
        let mut acc = 0f32;
        for (j, &h) in taps.iter().enumerate() {
            let k = c + j as isize - half as isize;
            if k >= 0 && (k as usize) < x.len() {
                acc += h * x[k as usize];
            }
        }
        out.push(acc);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrip() {
        let x: Vec<f32> = (0..1000)
            .map(|i| ((i * 37) % 2000) as f32 - 1000.0)
            .collect();
        let (y, r) = read_wav(&write_wav(&x, 12000)).unwrap();
        assert_eq!(r, 12000);
        assert_eq!(x, y);
    }

    #[test]
    fn resample_keeps_tone() {
        let fs = 48000.0;
        let x: Vec<f32> = (0..48000)
            .map(|i| (2.0 * PI * 1000.0 * i as f64 / fs).sin() as f32)
            .collect();
        for y in [resample(&x, fs, 12000.0), decimate(&x, 4)] {
            assert_eq!(y.len(), 12000);
            let rms = (y[1000..11000].iter().map(|v| v * v).sum::<f32>() / 10000.0).sqrt();
            assert!(
                (rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.01,
                "rms {rms}"
            );
            // phase check against an ideal 12 kHz tone
            let e: f32 = (1000..11000)
                .map(|i| (y[i] - (2.0 * PI * 1000.0 * i as f64 / 12000.0).sin() as f32).abs())
                .fold(0.0, f32::max);
            assert!(e < 0.01, "err {e}");
        }
    }
}
