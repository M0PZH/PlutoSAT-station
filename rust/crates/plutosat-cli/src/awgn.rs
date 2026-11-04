//! `plutosat awgn`: the PL self-test noise source on the AD9363 rx0 samples
//! (port of awgn/sw/rx_awgn.c).
//!
//!   awgn                      show the state and the measured powers
//!   awgn -x                   off (samples pass unchanged)
//!   awgn -s SIGMA [-g GAIN]   noise sigma per component in ADC LSB
//!   awgn -e ESN0 -r SYMRATE [-F FS] [-T DBFS]
//!                             noise for this Es/N0 (dB): measures the signal
//!                             power first (noise off), then sets the signal
//!                             gain and the noise so that signal + noise sit
//!                             at -T dBFS (full scale: complex amplitude 2048)
//!
//! Es/N0 = P * fs / (2 sigma^2 * Rs), P the signal power (I^2 + Q^2) at the
//! noise source: with RF loopback the receiver's own noise is not counted.

use crate::common::*;
use plutosat_hw::{Ad9361, CoreDev};
use plutosat_regs::rx_awgn as reg;

/// generator sigma (16 bytes summed)
pub const SIGMA_G: f64 = 295.6010825419961;

#[derive(clap::Args, Clone, Debug)]
pub struct AwgnArgs {
    /// off (samples pass unchanged)
    #[arg(short = 'x')]
    pub off: bool,
    /// noise sigma per component in ADC LSB
    #[arg(short = 's')]
    pub sigma: Option<f64>,
    /// noise for this Es/N0 in dB (needs -r)
    #[arg(short = 'e', allow_hyphen_values = true)]
    pub esn0: Option<f64>,
    /// symbol rate for -e, S/s
    #[arg(short = 'r', value_parser = parse_hz)]
    pub sym_rate: Option<f64>,
    /// rx0 signal gain (linear, 0 .. 3.99; with -e: fixed, -T ignored)
    #[arg(short = 'g')]
    pub gain: Option<f64>,
    /// ADC sample rate (default: from ad9361-phy)
    #[arg(short = 'F', value_parser = parse_hz)]
    pub fs: Option<f64>,
    /// signal + noise level for -e, dBFS
    #[arg(short = 'T', default_value = "-12", allow_hyphen_values = true)]
    pub tdbfs: f64,
    /// print only the resulting Es/N0 (or sigma)
    #[arg(short = 'q')]
    pub quiet: bool,
}

/// Mean of `n` fresh meter windows (2^16 samples each): (P_IN, P_OUT).
pub fn measure(d: &CoreDev, n: u32) -> (f64, f64) {
    let (mut a, mut b) = (0.0, 0.0);
    let c = d.rd(reg::P_COUNT);
    // the window running now may straddle a change: skip it
    while d.rd(reg::P_COUNT).wrapping_sub(c) < 2 {
        sleep_s(1e-3);
    }
    for _ in 0..n {
        let c = d.rd(reg::P_COUNT);
        while d.rd(reg::P_COUNT) == c {
            sleep_s(1e-3);
        }
        a += d.rd(reg::P_IN) as f64;
        b += d.rd(reg::P_OUT) as f64;
    }
    (a / n as f64, b / n as f64)
}

/// Noise off, unity gain.
pub fn off(d: &CoreDev) {
    d.wr(reg::CTRL, 0);
    d.wr(reg::GAIN, reg::GAIN_ONE);
    d.wr(reg::NSCALE, 0);
}

pub fn adc_rate() -> Option<f64> {
    Ad9361::open().ok()?.rx_sample_rate().ok().filter(|f| *f > 0.0)
}

/// Set the noise for an Es/N0 (the -e path): returns the sigma to apply
/// and the gain.
pub fn plan_esn0(d: &CoreDev, esn0: f64, rs: f64, fs: f64, gain: Option<f64>, tdbfs: f64) -> Res<(f64, f64)> {
    // signal power without noise, at unity gain
    d.wr(reg::CTRL, 0);
    let (pin, _) = measure(d, 8);
    if pin < 1.0 {
        return fail(format!("no signal on rx0 (P = {pin:.2})"));
    }
    // noise / signal power ratio k; total g^2 P (1 + k) = target
    let k = fs / (rs * 10f64.powf(esn0 / 10.0));
    let g = match gain {
        Some(g) => g,
        None => {
            let pt = 2048.0 * 2048.0 * 10f64.powf(tdbfs / 10.0);
            (pt / (pin * (1.0 + k))).sqrt().min(3.99)
        }
    };
    Ok(((pin * g * g * k / 2.0).sqrt(), g))
}

/// Apply sigma and gain, noise on.
pub fn apply(d: &CoreDev, sigma: f64, gain: f64) -> Res<()> {
    let ns = (sigma / SIGMA_G * 16384.0).round() as i64;
    if ns > reg::NSCALE_MAX as i64 {
        return fail(format!(
            "sigma {sigma:.1} too large (max {:.1} at this gain); lower -g",
            reg::NSCALE_MAX as f64 * SIGMA_G / 16384.0
        ));
    }
    d.wr(reg::GAIN, reg::gain::GAIN.val((gain * 16384.0).round() as u32));
    d.wr(reg::NSCALE, reg::nscale::NSCALE.val(ns as u32));
    d.wr(reg::CTRL, reg::ctrl::ENABLE.val(1));
    Ok(())
}

/// The current gain and sigma from the registers.
pub fn state(d: &CoreDev) -> (bool, f64, f64) {
    let en = reg::ctrl::ENABLE.get(d.rd(reg::CTRL)) == 1;
    let g = d.rd(reg::GAIN) as f64 / 16384.0;
    let sg = d.rd(reg::NSCALE) as f64 * SIGMA_G / 16384.0;
    (en, g, sg)
}

pub fn esn0_of(pin: f64, g: f64, sg: f64, fs: f64, rs: f64) -> f64 {
    10.0 * (pin * g * g * fs / (2.0 * sg * sg * rs)).log10()
}

/// `rx-awgn -q -e ESN0 -r RS -F FS` for the self-test: the Es/N0 set.
pub fn set_esn0_quiet(d: &CoreDev, esn0: f64, rs: f64, fs: f64) -> Res<f64> {
    let (sigma, g) = plan_esn0(d, esn0, rs, fs, None, -12.0)?;
    apply(d, sigma, g)?;
    let (_, g, sg) = state(d);
    let (pin, _) = measure(d, 4);
    Ok(esn0_of(pin, g, sg, fs, rs))
}

pub fn main(a: AwgnArgs) -> Res<()> {
    if a.esn0.is_some() && a.sym_rate.unwrap_or(0.0) <= 0.0 {
        return usage("usage: plutosat awgn [-x] [-s SIGMA | -e ESN0 -r SYMRATE [-T DBFS]] [-g GAIN] [-F FS] [-q]");
    }
    let gain = a.gain.unwrap_or(1.0);
    if !(0.0..4.0).contains(&gain) {
        return usage("gain must be 0 .. 3.99");
    }
    let d = CoreDev::open(&reg::CORE)?;
    if a.off {
        off(&d);
        return Ok(());
    }
    let rs = a.sym_rate.unwrap_or(0.0);
    let mut fs = a.fs.unwrap_or(0.0);
    let mut sigma = a.sigma;
    let mut gain = gain;
    if let Some(e) = a.esn0 {
        if fs == 0.0 {
            fs = adc_rate().unwrap_or(0.0);
        }
        if fs == 0.0 {
            return fail("cannot read the ADC rate, use -F");
        }
        let (s, g) = plan_esn0(&d, e, rs, fs, a.gain, a.tdbfs)?;
        sigma = Some(s);
        gain = g;
    }
    if let Some(s) = sigma.filter(|s| *s >= 0.0) {
        apply(&d, s, gain)?;
    }
    // report
    let (en, g, sg) = state(&d);
    let (pin, pout) = measure(&d, 4);
    if a.quiet {
        if a.esn0.is_some() {
            println!("{:.2}", esn0_of(pin, g, sg, fs, rs));
        } else {
            println!("{sg:.2}");
        }
        return Ok(());
    }
    println!("noise {}, gain {g:.4}, sigma {:.2} LSB per component", if en { "on" } else { "off" }, if en { sg } else { 0.0 });
    println!(
        "rx0 power: in {pin:.1}, out {pout:.1} (expected {:.1})",
        if en { pin * g * g + 2.0 * sg * sg } else { pin }
    );
    if en && rs > 0.0 && fs > 0.0 {
        println!("Es/N0 {:.2} dB at {rs:.0} S/s, fs {fs:.0}", esn0_of(pin, g, sg, fs, rs));
    }
    Ok(())
}
