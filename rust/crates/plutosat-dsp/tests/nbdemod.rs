//! Narrowband demodulator with synthetic signals.

use plutosat_dsp::nbdemod::{AgcConfig, Demod, DemodConfig, Mode, FS_IN, FS_OUT};
use std::f64::consts::PI;

/// Complex tones at 48 kHz: (freq Hz, amplitude FS), interleaved int16.
fn tones(spec: &[(f64, f64)], n: usize, phase0: usize) -> Vec<i16> {
    let mut v = Vec::with_capacity(2 * n);
    for k in phase0..phase0 + n {
        let (mut i, mut q) = (0.0, 0.0);
        for &(f, a) in spec {
            let p = 2.0 * PI * f * k as f64 / FS_IN;
            i += a * p.cos();
            q += a * p.sin();
        }
        v.push((i * 32767.0).round() as i16);
        v.push((q * 32767.0).round() as i16);
    }
    v
}

fn demod(cfg: DemodConfig, iq: &[i16]) -> Vec<f32> {
    let mut d = Demod::new(cfg).unwrap();
    let mut out = Vec::new();
    let mut f = Vec::with_capacity(iq.len() / 2);
    for c in iq.chunks_exact(2) {
        f.push([c[0] as f32 / 32768.0, c[1] as f32 / 32768.0]);
    }
    d.process_f32(&f, |x| out.push(x));
    out
}

/// Amplitude of the component at `f` (Hz, 12 kHz audio), Hann-windowed DFT bin.
fn amp_at(x: &[f32], f: f64) -> f64 {
    let n = x.len();
    let (mut re, mut im, mut wsum) = (0.0, 0.0, 0.0);
    for (k, &v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * PI * k as f64 / n as f64).cos();
        let p = 2.0 * PI * f * k as f64 / FS_OUT;
        re += w * v as f64 * p.cos();
        im += w * v as f64 * p.sin();
        wsum += w;
    }
    2.0 * (re * re + im * im).sqrt() / wsum
}

/// RMS of what is left after removing the best-fit sinusoid at `f`.
fn residual(x: &[f32], f: f64) -> f64 {
    let (mut cc, mut ss, mut cs, mut xc, mut xs) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (k, &v) in x.iter().enumerate() {
        let p = 2.0 * PI * f * k as f64 / FS_OUT;
        let (c, s) = (p.cos(), p.sin());
        cc += c * c;
        ss += s * s;
        cs += c * s;
        xc += v as f64 * c;
        xs += v as f64 * s;
    }
    let det = cc * ss - cs * cs;
    let a = (xc * ss - xs * cs) / det;
    let b = (xs * cc - xc * cs) / det;
    let e: f64 = x
        .iter()
        .enumerate()
        .map(|(k, &v)| {
            let p = 2.0 * PI * f * k as f64 / FS_OUT;
            let r = v as f64 - a * p.cos() - b * p.sin();
            r * r
        })
        .sum();
    (e / x.len() as f64).sqrt()
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

/// Steady-state part of the audio (skip the filter start-up).
fn steady(x: &[f32]) -> &[f32] {
    &x[2400..]
}

fn manual(mode: Mode, bw: f64) -> DemodConfig {
    let mut c = if mode == Mode::Cw { DemodConfig::cw(bw) } else { DemodConfig::ssb(mode, bw) };
    c.agc = AgcConfig::manual(0.0);
    c
}

#[test]
fn ssb_tone_to_audio() {
    for (mode, sign) in [(Mode::Usb, 1.0), (Mode::Lsb, -1.0)] {
        for bw in [2400.0, 2700.0, 3000.0] {
            let (lo, hi) = plutosat_dsp::nbdemod::ssb_edges(bw);
            for f in [lo + 250.0, 1000.0, 1777.0, hi - 250.0] {
                let a = demod(manual(mode, bw), &tones(&[(sign * f, 0.1)], 48000, 0));
                let s = steady(&a);
                let got = amp_at(s, f);
                assert!((db(got / 0.1)).abs() < 0.5, "{mode:?} {bw} {f} Hz: {:.2} dB", db(got / 0.1));
                // the rest of the spectrum (spurs, images) well below
                let resid = residual(s, f);
                assert!(db(resid / got) < -60.0, "{mode:?} {f} Hz: residual {:.1} dB", db(resid / got));
            }
            // -6 dB at the band edges
            for f in [lo, hi] {
                let a = demod(manual(mode, bw), &tones(&[(sign * f, 0.1)], 24000, 0));
                let g = db(amp_at(steady(&a), f) / 0.1);
                assert!((g + 6.0).abs() < 1.0, "{mode:?} {bw} edge {f}: {g:.2} dB");
            }
        }
    }
}

#[test]
fn opposite_sideband_rejection() {
    let mut worst = f64::INFINITY;
    for (mode, sign) in [(Mode::Usb, 1.0), (Mode::Lsb, -1.0)] {
        for bw in [2400.0, 2700.0, 3000.0] {
            let (lo, hi) = plutosat_dsp::nbdemod::ssb_edges(bw);
            let mut f = lo;
            while f <= hi {
                let want = amp_at(steady(&demod(manual(mode, bw), &tones(&[(sign * f, 0.1)], 24000, 0))), f);
                let other = rms(steady(&demod(manual(mode, bw), &tones(&[(-sign * f, 0.1)], 24000, 0)))) * 2f64.sqrt();
                let rej = db(want / other.max(1e-12));
                worst = worst.min(rej);
                assert!(rej >= 40.0, "{mode:?} {bw}: {f} Hz rejected only {rej:.1} dB");
                f += 100.0;
            }
        }
    }
    eprintln!("opposite sideband rejection over the passband: >= {worst:.1} dB");
    assert!(worst >= 55.0);
}

#[test]
fn out_of_channel_rejected() {
    // signals outside the audio band, including the ones that would alias
    // in the 48 -> 12 kHz decimation, in USB 2.7 kHz
    for f in [-23000.0, -16000.0, -9000.0, -4500.0, 3800.0, 4500.0, 6000.0, 8000.0, 9100.0, 10000.0, 12000.0, 13000.0, 15000.0, 20000.0, 22500.0] {
        let a = demod(manual(Mode::Usb, 2700.0), &tones(&[(f, 0.5)], 24000, 0));
        let r = db(rms(steady(&a)) * 2f64.sqrt() / 0.5);
        assert!(r < -60.0, "{f} Hz leaks at {r:.1} dB");
    }
}

#[test]
fn cw_filter() {
    let pitch = 700.0;
    for (bw, inband, outband) in [(500.0, [0.0, 100.0, -150.0], [450.0, -450.0, 1000.0]), (200.0, [0.0, 40.0, -50.0], [200.0, -200.0, -400.0])] {
        for f in inband {
            let a = demod(manual(Mode::Cw, bw), &tones(&[(f, 0.1)], 48000, 0));
            let s = &a[6000..];
            let g = amp_at(s, pitch + f);
            assert!(db(g / 0.1).abs() < 1.0, "CW {bw}: {f} Hz -> {} Hz at {:.2} dB", pitch + f, db(g / 0.1));
        }
        for f in outband {
            let a = demod(manual(Mode::Cw, bw), &tones(&[(f, 0.1)], 48000, 0));
            let r = db(rms(&a[6000..]) * 2f64.sqrt() / 0.1);
            assert!(r < -60.0, "CW {bw}: {f} Hz leaks at {r:.1} dB");
        }
    }
    // other pitch
    let mut c = manual(Mode::Cw, 500.0);
    c.cw_pitch_hz = 600.0;
    let a = demod(c, &tones(&[(50.0, 0.1)], 48000, 0));
    assert!(db(amp_at(&a[6000..], 650.0) / 0.1).abs() < 1.0);
}

#[test]
fn fine_tuning() {
    let mut c = manual(Mode::Usb, 2700.0);
    c.tune_hz = 7500.0;
    let a = demod(c.clone(), &tones(&[(7500.0 + 1200.0, 0.1), (1200.0, 0.1)], 48000, 0));
    let s = steady(&a);
    assert!(db(amp_at(s, 1200.0) / 0.1).abs() < 0.5);
    assert!(db(residual(s, 1200.0) / 0.1) < -60.0, "{:.1}", db(residual(s, 1200.0) / 0.1));
}

#[test]
fn agc_settles() {
    let cfg = DemodConfig::ssb(Mode::Usb, 2700.0); // medium AGC, target 0.3
    let target = cfg.agc.target as f64;
    let mut d = Demod::new(cfg).unwrap();
    let mut out: Vec<f32> = Vec::new();
    let mut t = 0;
    let mut run = |d: &mut Demod, amp: f64, secs: f64, out: &mut Vec<f32>| {
        let n = (secs * FS_IN) as usize;
        let iq = tones(&[(1000.0, amp)], n, t);
        t += n;
        let mut f = Vec::new();
        for c in iq.chunks_exact(2) {
            f.push([c[0] as f32 / 32768.0, c[1] as f32 / 32768.0]);
        }
        d.process_f32(&f, |x| out.push(x));
    };
    // weak signal: -60 dBFS
    run(&mut d, 1e-3, 1.0, &mut out);
    let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, v| m.max(v.abs())) as f64;
    let weak = peak(&out[6000..12000]);
    assert!(db(weak / target).abs() < 1.0, "weak signal level {:.2} dB re target", db(weak / target));
    // +40 dB step: no overshoot, settled within 10 ms
    let n0 = out.len();
    run(&mut d, 0.1, 1.0, &mut out);
    let all = peak(&out[n0..]);
    assert!(db(all / target) < 0.5, "overshoot {:.2} dB", db(all / target));
    let settled = peak(&out[n0 + 120 + 240..n0 + 6000]); // after 10 ms + filter delay
    assert!(db(settled / target).abs() < 1.0, "after the step {:.2} dB", db(settled / target));
    // -30 dB step down: held for the hang time, then back to target
    let n1 = out.len();
    run(&mut d, 0.1 * 10f64.powf(-30.0 / 20.0), 3.0, &mut out);
    let hold = peak(&out[n1 + 600..n1 + 3000]); // 50..250 ms: hang (300 ms)
    assert!((db(hold / target) + 30.0).abs() < 1.5, "during hang {:.2} dB", db(hold / target));
    let back = peak(&out[out.len() - 6000..]);
    assert!(db(back / target).abs() < 1.0, "recovered {:.2} dB", db(back / target));
    // nothing at all: the gain stops at max_gain
    let mut d = Demod::new(DemodConfig::ssb(Mode::Usb, 2700.0)).unwrap();
    let mut o = Vec::new();
    d.process(&vec![0i16; 2 * 48000], &mut o);
    assert!((d.agc_gain_db() - 70.0).abs() < 0.01);
}

#[test]
fn chunking_does_not_matter() {
    let iq = tones(&[(1300.0, 0.05), (-700.0, 0.02), (9000.0, 0.3)], 30000, 0);
    for mode in [Mode::Usb, Mode::Lsb, Mode::Cw] {
        let mut d1 = Demod::new(DemodConfig::for_mode(mode)).unwrap();
        let mut a = Vec::new();
        d1.process(&iq, &mut a);
        let mut d2 = Demod::new(DemodConfig::for_mode(mode)).unwrap();
        let mut b = Vec::new();
        let mut pos = 0;
        let mut k = 1;
        while pos < iq.len() {
            let n = (2 * (k * 37 % 500) + 2).min(iq.len() - pos); // whole I/Q pairs
            d2.process(&iq[pos..pos + n], &mut b);
            pos += n;
            k += 1;
        }
        assert!(a.len() <= 7500 && a.len() + 8 >= 7500, "{}", a.len()); // CW: blocks of 8
        assert_eq!(a, b, "{mode:?}");
    }
}

#[test]
fn bad_configs() {
    let mut c = DemodConfig::ssb(Mode::Usb, 2700.0);
    c.ssb_high_hz = 4500.0;
    assert!(Demod::new(c).is_err());
    let mut c = DemodConfig::cw(500.0);
    c.cw_pitch_hz = 5000.0;
    assert!(Demod::new(c).is_err());
    let c = DemodConfig { tune_hz: 25000.0, ..DemodConfig::default() };
    assert!(Demod::new(c).is_err());
    assert_eq!("LSB".parse::<Mode>().unwrap(), Mode::Lsb);
}

#[test]
fn reconfigure() {
    let mut d = Demod::new(DemodConfig::for_mode(Mode::Usb)).unwrap();
    let mut out = Vec::new();
    d.process(&tones(&[(1000.0, 0.1)], 4800, 0), &mut out);
    d.set_config(DemodConfig::cw(200.0)).unwrap();
    assert_eq!(d.config().mode, Mode::Cw);
    d.process(&tones(&[(1000.0, 0.1)], 4800, 4800), &mut out);
    assert_eq!(out.len(), 2400);
    let c = d.cost();
    assert!(c.lpf_rate == 1500.0 && c.stages == 3, "{c:?}");
}
