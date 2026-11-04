//! A small mixed-radix FFT (radices 2, 3, 4, 5 and a generic odd radix),
//! single precision, with precomputed twiddles; plus a real-input forward
//! transform built on a half-size complex one.
//!
//! The algorithm is the self-sorting Stockham decimation-in-frequency
//! formulation: every stage reads one buffer and writes the other, so no
//! bit-reversal pass is needed and any factorisation works. The decoder
//! needs lengths such as 90000 = 2^4 3^2 5^4 (15 s at 12 kHz, real), 3000
//! and 1920, which is why this is not radix-2 only.

use std::f64::consts::PI;

/// Complex number, f32.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct C32 {
    pub re: f32,
    pub im: f32,
}

impl C32 {
    #[inline(always)]
    pub const fn new(re: f32, im: f32) -> C32 {
        C32 { re, im }
    }
    #[inline(always)]
    pub fn conj(self) -> C32 {
        C32::new(self.re, -self.im)
    }
    #[inline(always)]
    pub fn norm2(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
    #[inline(always)]
    pub fn abs(self) -> f32 {
        self.norm2().sqrt()
    }
    #[inline(always)]
    pub fn scale(self, s: f32) -> C32 {
        C32::new(self.re * s, self.im * s)
    }
    /// e^{j phi}
    #[inline]
    pub fn expj(phi: f64) -> C32 {
        C32::new(phi.cos() as f32, phi.sin() as f32)
    }
}

impl std::ops::Add for C32 {
    type Output = C32;
    #[inline(always)]
    fn add(self, o: C32) -> C32 {
        C32::new(self.re + o.re, self.im + o.im)
    }
}
impl std::ops::Sub for C32 {
    type Output = C32;
    #[inline(always)]
    fn sub(self, o: C32) -> C32 {
        C32::new(self.re - o.re, self.im - o.im)
    }
}
impl std::ops::Mul for C32 {
    type Output = C32;
    #[inline(always)]
    fn mul(self, o: C32) -> C32 {
        C32::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}
impl std::ops::AddAssign for C32 {
    #[inline(always)]
    fn add_assign(&mut self, o: C32) {
        self.re += o.re;
        self.im += o.im;
    }
}

struct Stage {
    radix: usize,
    /// Sub-sequence length after this stage (n / radix).
    m: usize,
    /// Stride (product of the radices of the previous stages).
    s: usize,
    /// Twiddles w_n^{p t}, p in 0..m, t in 1..radix, row-major [p][t-1].
    tw: Vec<C32>,
    /// Generic radix only: the radix's own roots of unity.
    roots: Vec<C32>,
}

/// A planned complex FFT of one length and direction.
pub struct Fft {
    n: usize,
    stages: Vec<Stage>,
    inverse: bool,
}

fn factorize(mut n: usize) -> Vec<usize> {
    let mut f = Vec::new();
    while n.is_multiple_of(4) {
        f.push(4);
        n /= 4;
    }
    for p in [2usize, 3, 5] {
        while n.is_multiple_of(p) {
            f.push(p);
            n /= p;
        }
    }
    let mut p = 7;
    while n > 1 {
        while n.is_multiple_of(p) {
            f.push(p);
            n /= p;
        }
        p += 2;
    }
    f
}

impl Fft {
    /// Plans a transform of length `n` (any n >= 1; fast for 2^a 3^b 5^c).
    /// Forward: X[k] = sum x[n] e^{-j 2 pi k n / N}; inverse: e^{+j...},
    /// both unnormalised.
    pub fn new(n: usize, inverse: bool) -> Fft {
        assert!(n >= 1);
        let sign = if inverse { 1.0 } else { -1.0 };
        let mut stages = Vec::new();
        let mut len = n;
        let mut s = 1;
        for radix in factorize(n) {
            let m = len / radix;
            let mut tw = Vec::with_capacity(m * (radix - 1));
            for p in 0..m {
                for t in 1..radix {
                    tw.push(C32::expj(sign * 2.0 * PI * (p * t) as f64 / len as f64));
                }
            }
            let roots = if radix > 5 {
                (0..radix)
                    .map(|k| C32::expj(sign * 2.0 * PI * k as f64 / radix as f64))
                    .collect()
            } else {
                Vec::new()
            };
            stages.push(Stage {
                radix,
                m,
                s,
                tw,
                roots,
            });
            len = m;
            s *= radix;
        }
        Fft { n, stages, inverse }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// In-place transform of `x` (length n), using `scratch` (length n).
    pub fn process(&self, x: &mut [C32], scratch: &mut [C32]) {
        assert_eq!(x.len(), self.n);
        assert!(scratch.len() >= self.n);
        let scratch = &mut scratch[..self.n];
        let mut in_x = true;
        for st in &self.stages {
            if in_x {
                self.stage(st, x, scratch);
            } else {
                self.stage(st, scratch, x);
            }
            in_x = !in_x;
        }
        if !in_x {
            x.copy_from_slice(scratch);
        }
    }

    fn stage(&self, st: &Stage, x: &[C32], y: &mut [C32]) {
        let (m, s) = (st.m, st.s);
        let ms = m * s;
        let r = st.radix;
        // input sub-sequence k, element (p, q) is x[k*ms + p*s + q];
        // output element (p, t, q) is y[p*r*s + t*s + q]
        let inv = self.inverse;
        // forward: multiply by -j is (re, im) -> (im, -re); inverse: +j
        let rot = |a: C32| {
            if inv {
                C32::new(-a.im, a.re)
            } else {
                C32::new(a.im, -a.re)
            }
        };
        match r {
            2 => {
                let (x0, x1) = x[..2 * ms].split_at(ms);
                for (p, yc) in y[..2 * ms].chunks_exact_mut(2 * s).enumerate() {
                    let w1 = st.tw[p];
                    let (y0, y1) = yc.split_at_mut(s);
                    let a0 = &x0[p * s..p * s + s];
                    let a1 = &x1[p * s..p * s + s];
                    for q in 0..s {
                        let (a, b) = (a0[q], a1[q]);
                        y0[q] = a + b;
                        y1[q] = (a - b) * w1;
                    }
                }
            }
            3 => {
                let c = -0.5f32;
                let sn = if inv { 0.866_025_4f32 } else { -0.866_025_4f32 };
                let (x0, rest) = x[..3 * ms].split_at(ms);
                let (x1, x2) = rest.split_at(ms);
                for (p, yc) in y[..3 * ms].chunks_exact_mut(3 * s).enumerate() {
                    let w1 = st.tw[2 * p];
                    let w2 = st.tw[2 * p + 1];
                    let (y0, rest) = yc.split_at_mut(s);
                    let (y1, y2) = rest.split_at_mut(s);
                    let (b0, b1, b2) = (
                        &x0[p * s..p * s + s],
                        &x1[p * s..p * s + s],
                        &x2[p * s..p * s + s],
                    );
                    for q in 0..s {
                        let (a0, a1, a2) = (b0[q], b1[q], b2[q]);
                        let t1 = a1 + a2;
                        let t2 = a0 + t1.scale(c);
                        let d = a1 - a2;
                        let t3 = C32::new(-d.im * sn, d.re * sn); // j*sn*(a1-a2)
                        y0[q] = a0 + t1;
                        y1[q] = (t2 + t3) * w1;
                        y2[q] = (t2 - t3) * w2;
                    }
                }
            }
            4 if s == 1 => {
                let (x0, rest) = x[..4 * ms].split_at(ms);
                let (x1, rest) = rest.split_at(ms);
                let (x2, x3) = rest.split_at(ms);
                for (((((&a0, &a1), &a2), &a3), yc), w) in x0
                    .iter()
                    .zip(x1)
                    .zip(x2)
                    .zip(x3)
                    .zip(y[..4 * ms].chunks_exact_mut(4))
                    .zip(st.tw.chunks_exact(3))
                {
                    let b0 = a0 + a2;
                    let b1 = a0 - a2;
                    let b2 = a1 + a3;
                    let b3 = rot(a1 - a3);
                    yc[0] = b0 + b2;
                    yc[1] = (b1 + b3) * w[0];
                    yc[2] = (b0 - b2) * w[1];
                    yc[3] = (b1 - b3) * w[2];
                }
            }
            4 => {
                let (x0, rest) = x[..4 * ms].split_at(ms);
                let (x1, rest) = rest.split_at(ms);
                let (x2, x3) = rest.split_at(ms);
                for (p, yc) in y[..4 * ms].chunks_exact_mut(4 * s).enumerate() {
                    let w1 = st.tw[3 * p];
                    let w2 = st.tw[3 * p + 1];
                    let w3 = st.tw[3 * p + 2];
                    let (y0, rest) = yc.split_at_mut(s);
                    let (y1, rest) = rest.split_at_mut(s);
                    let (y2, y3) = rest.split_at_mut(s);
                    let (c0, c1, c2, c3) = (
                        &x0[p * s..p * s + s],
                        &x1[p * s..p * s + s],
                        &x2[p * s..p * s + s],
                        &x3[p * s..p * s + s],
                    );
                    for q in 0..s {
                        let (a0, a1, a2, a3) = (c0[q], c1[q], c2[q], c3[q]);
                        let b0 = a0 + a2;
                        let b1 = a0 - a2;
                        let b2 = a1 + a3;
                        let b3 = rot(a1 - a3);
                        y0[q] = b0 + b2;
                        y1[q] = (b1 + b3) * w1;
                        y2[q] = (b0 - b2) * w2;
                        y3[q] = (b1 - b3) * w3;
                    }
                }
            }
            5 => {
                let sg = if inv { 1.0f32 } else { -1.0f32 };
                let c1 = 0.309_017_f32; // cos(2pi/5)
                let c2 = -0.809_017_f32; // cos(4pi/5)
                let s1 = sg * 0.951_056_5_f32; // sin(2pi/5)
                let s2 = sg * 0.587_785_25_f32; // sin(4pi/5)
                let (x0, rest) = x[..5 * ms].split_at(ms);
                let (x1, rest) = rest.split_at(ms);
                let (x2, rest) = rest.split_at(ms);
                let (x3, x4) = rest.split_at(ms);
                for (p, yc) in y[..5 * ms].chunks_exact_mut(5 * s).enumerate() {
                    let w = &st.tw[4 * p..4 * p + 4];
                    let (y0, rest) = yc.split_at_mut(s);
                    let (y1, rest) = rest.split_at_mut(s);
                    let (y2, rest) = rest.split_at_mut(s);
                    let (y3, y4) = rest.split_at_mut(s);
                    let o = p * s;
                    let (e0, e1, e2, e3, e4) = (
                        &x0[o..o + s],
                        &x1[o..o + s],
                        &x2[o..o + s],
                        &x3[o..o + s],
                        &x4[o..o + s],
                    );
                    for q in 0..s {
                        let (a0, a1, a2, a3, a4) = (e0[q], e1[q], e2[q], e3[q], e4[q]);
                        let b1 = a1 + a4;
                        let b2 = a2 + a3;
                        let d1 = a1 - a4;
                        let d2 = a2 - a3;
                        let r1 = a0 + b1.scale(c1) + b2.scale(c2);
                        let r2 = a0 + b1.scale(c2) + b2.scale(c1);
                        // j * (s1 d1 + s2 d2), j * (s2 d1 - s1 d2)
                        let i1 = d1.scale(s1) + d2.scale(s2);
                        let i2 = d1.scale(s2) - d2.scale(s1);
                        let j1 = C32::new(-i1.im, i1.re);
                        let j2 = C32::new(-i2.im, i2.re);
                        y0[q] = a0 + b1 + b2;
                        y1[q] = (r1 + j1) * w[0];
                        y2[q] = (r2 + j2) * w[1];
                        y3[q] = (r2 - j2) * w[2];
                        y4[q] = (r1 - j1) * w[3];
                    }
                }
            }
            r => {
                let mut a = vec![C32::default(); r];
                for p in 0..m {
                    for q in 0..s {
                        for (k, ak) in a.iter_mut().enumerate() {
                            *ak = x[q + s * (p + k * m)];
                        }
                        for t in 0..r {
                            let mut acc = C32::default();
                            for (k, ak) in a.iter().enumerate() {
                                acc += *ak * st.roots[(k * t) % r];
                            }
                            let w = if t == 0 {
                                C32::new(1.0, 0.0)
                            } else {
                                st.tw[p * (r - 1) + t - 1]
                            };
                            y[q + s * (r * p + t)] = acc * w;
                        }
                    }
                }
            }
        }
    }
}

/// Forward FFT of a real sequence of even length n, returning bins
/// 0..=n/2 (unnormalised, X[k] = sum x[i] e^{-j 2 pi k i / n}).
pub struct RealFft {
    n: usize,
    half: Fft,
    /// e^{-j 2 pi k / n}, k in 0..n/2
    tw: Vec<C32>,
    buf: Vec<C32>,
    scratch: Vec<C32>,
}

impl RealFft {
    pub fn new(n: usize) -> RealFft {
        assert!(n >= 2 && n.is_multiple_of(2));
        let h = n / 2;
        RealFft {
            n,
            half: Fft::new(h, false),
            tw: (0..h)
                .map(|k| C32::expj(-2.0 * PI * k as f64 / n as f64))
                .collect(),
            buf: vec![C32::default(); h],
            scratch: vec![C32::default(); h],
        }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// `x`: up to n samples (shorter input is zero padded); `out`: n/2+1 bins.
    pub fn process(&mut self, x: &[f32], out: &mut [C32]) {
        let h = self.n / 2;
        assert!(out.len() > h);
        let full = (x.len() / 2).min(h);
        for (b, p) in self.buf[..full].iter_mut().zip(x.chunks_exact(2)) {
            *b = C32::new(p[0], p[1]);
        }
        for (i, b) in self.buf.iter_mut().enumerate().skip(full) {
            let re = x.get(2 * i).copied().unwrap_or(0.0);
            let im = x.get(2 * i + 1).copied().unwrap_or(0.0);
            *b = C32::new(re, im);
        }
        self.half.process(&mut self.buf, &mut self.scratch);
        let z = &self.buf;
        out[0] = C32::new(z[0].re + z[0].im, 0.0);
        out[h] = C32::new(z[0].re - z[0].im, 0.0);
        for k in 1..h {
            let a = z[k];
            let b = z[h - k].conj();
            let e = (a + b).scale(0.5); // even part
            let d = (a - b).scale(0.5); // odd part times j
                                        // odd = -j d
            let o = C32::new(d.im, -d.re);
            out[k] = e + o * self.tw[k];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dft(x: &[C32], inverse: bool) -> Vec<C32> {
        let n = x.len();
        let sg = if inverse { 1.0 } else { -1.0 };
        (0..n)
            .map(|k| {
                let mut re = 0.0f64;
                let mut im = 0.0f64;
                for (i, v) in x.iter().enumerate() {
                    let ph = sg * 2.0 * PI * ((k * i) % n) as f64 / n as f64;
                    re += v.re as f64 * ph.cos() - v.im as f64 * ph.sin();
                    im += v.re as f64 * ph.sin() + v.im as f64 * ph.cos();
                }
                C32::new(re as f32, im as f32)
            })
            .collect()
    }

    #[test]
    fn matches_dft() {
        let mut seed = 1u32;
        for n in [
            1usize, 2, 3, 4, 5, 6, 7, 8, 12, 15, 16, 20, 30, 49, 60, 64, 77, 120, 128, 360, 375,
            1000,
        ] {
            for inverse in [false, true] {
                let x: Vec<C32> = (0..n)
                    .map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let a = (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let b = (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
                        C32::new(a, b)
                    })
                    .collect();
                let want = dft(&x, inverse);
                let mut y = x.clone();
                let mut s = vec![C32::default(); n];
                Fft::new(n, inverse).process(&mut y, &mut s);
                let err = y
                    .iter()
                    .zip(&want)
                    .map(|(a, b)| (*a - *b).abs())
                    .fold(0.0f32, f32::max);
                assert!(
                    err < 1e-4 * (n as f32).sqrt().max(1.0),
                    "n={n} inv={inverse} err={err}"
                );
            }
        }
    }

    #[test]
    fn real_matches_complex() {
        for n in [2usize, 4, 6, 10, 30, 64, 360, 3840] {
            let x: Vec<f32> = (0..n)
                .map(|i| ((i * 7919) % 101) as f32 / 50.0 - 1.0)
                .collect();
            let xc: Vec<C32> = x.iter().map(|&v| C32::new(v, 0.0)).collect();
            let want = dft(&xc, false);
            let mut out = vec![C32::default(); n / 2 + 1];
            RealFft::new(n).process(&x, &mut out);
            for k in 0..=n / 2 {
                let e = (out[k] - want[k]).abs();
                assert!(e < 2e-3 * (n as f32).sqrt(), "n={n} k={k} err={e}");
            }
        }
    }
}
