//! Narrowband IQ channel filter design, port of `nbiq/model/nbiq.py`
//! (`design()`, `npairs_for()`, `allocate()`, `fir_check()`,
//! `finc_for()`), which is the source of truth (`nbiq/sw/nbiq.c`
//! replicates it in C).
//!
//! Per channel the PL core has an NCO/mixer (gain 4 from the 2^13 shift of
//! a 2^15 sine), a CIC of order 5 decimating by R (output shifted right by
//! `cshift`) and a decimate-by-2 FIR of `2 * npairs` real taps (output
//! shifted right by `oshift`); output rate fs / (2R).
//!
//! The core's limits (channel count, R range, FIR length and the FIR
//! engine's clock budget) are parameters ([`NbiqLimits`]);
//! [`NbiqLimits::default`] matches the model (nbiq 2.1: 8 channels, R up
//! to 128: 48 kS/s at R = 125, 500 kS/s at R = 12 for 12 MS/s).
//!
//! FIR allocation ([`allocate`]): every channel in use gets the same
//! number of tap pairs P, the most the shared FIR engine takes for the
//! channels' output rates together (filter quality depends on P alone, not
//! on the rate). A driver that keeps a fixed plan allocates once for the
//! whole plan; any subset of the plan then fits as well.

use crate::numpy::{kaiser, pairwise_sum};
use std::f64::consts::PI;

/// Quarter-wave sine table entries of the NCO.
pub const LUT_N: usize = 1024;
pub const LUT_AMP: i32 = 32767;

/// Core limits that the design depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct NbiqLimits {
    /// Number of channels (`NCH`).
    pub nch: usize,
    /// CIC decimation range (`R_MIN`, `R_MAX`).
    pub r_min: u32,
    pub r_max: u32,
    /// Most coefficient pairs per channel (`NPAIRS_MAX`).
    pub npairs_max: usize,
    /// CIC order (`CIC_N`).
    pub cic_n: u32,
    /// FIR engine clock (`CLK_HZ`).
    pub clk_hz: f64,
    /// FIR engine clocks per second for all channels (`FIR_LOAD`).
    pub fir_load: f64,
    /// FIR engine clocks per second per channel when all channels are in
    /// use (`FIR_BUDGET` = `FIR_LOAD / NCH`); each output sample costs
    /// `npairs + 1` clocks.
    pub fir_budget: f64,
    /// Sample buffer per channel, pairs (`FIR_PAIRS`).
    pub fir_pairs: usize,
    /// Job FIFO entries (`FIR_JQ`).
    pub fir_jq: usize,
}

impl Default for NbiqLimits {
    /// nbiq.py (nbiq 2.1, 8 channels): R 2..=128, 127 pairs, FIR load
    /// 0.9 * 100 MHz, budget per channel load / 8.
    fn default() -> Self {
        NbiqLimits::new(8, 2, 128, 127, 100e6)
    }
}

impl NbiqLimits {
    /// Limits with the model's rules: load `0.9 * clk_hz`, budget
    /// `load / nch`, 128-pair sample buffers, 32 FIFO entries.
    pub fn new(nch: usize, r_min: u32, r_max: u32, npairs_max: usize, clk_hz: f64) -> NbiqLimits {
        let fir_load = 0.9 * clk_hz;
        NbiqLimits {
            nch,
            r_min,
            r_max,
            npairs_max,
            cic_n: 5,
            clk_hz,
            fir_load,
            fir_budget: fir_load / nch as f64,
            fir_pairs: 128,
            fir_jq: 32,
        }
    }

    /// FIR budget per channel when `k` channels of one rate are in use:
    /// `FIR_LOAD / k` (the 2.0 drivers' equal share of the clocks; drivers
    /// now use [`allocate`], the same for channels of one rate).
    pub fn budget_for(&self, k: usize) -> f64 {
        self.fir_load / k.max(1) as f64
    }
}

/// `fir_check()`: the FIR engine bounds for the channels in use, given
/// their output rates and pair counts. Returns (load as a fraction of the
/// clock, FIFO entries needed, ok).
pub fn fir_check(fouts: &[f64], npairs: &[usize], lim: &NbiqLimits) -> (f64, usize, bool) {
    let clk = lim.clk_hz;
    let t: Vec<f64> = fouts.iter().map(|f| clk / f).collect();
    let s: usize = npairs.iter().sum();
    let load = fouts.iter().zip(npairs).map(|(f, &p)| f * (p + 1) as f64).sum::<f64>() / clk;
    let jq: usize = npairs.iter().zip(&t).map(|(&p, &t)| (((s as f64 - p as f64 + 2.0) / t).floor() as i64 + 1) as usize).sum();
    let buf = npairs.iter().zip(&t).all(|(&p, &t)| s as f64 <= (lim.fir_pairs as f64 - p as f64) * t);
    (load, jq, load <= lim.fir_load / clk + 1e-12 && jq <= lim.fir_jq && buf)
}

/// The FIR rates do not fit the engine (even with one pair each).
#[derive(Debug, Clone, PartialEq)]
pub struct AllocError(pub String);

impl std::fmt::Display for AllocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AllocError {}

/// `allocate()`: the tap pairs P every channel in use gets (output rates
/// `fouts`, any order): the largest the engine takes, at most
/// `npairs_max`:
///
/// ```text
/// P = clamp(floor(FIR_LOAD / sum(fouts) + 1e-9) - 1, 1, npairs_max)
/// while P > 1 and not fir_check(fouts, [P] * k): P -= 1
/// ```
///
/// Errors if even P = 1 does not fit (or `fouts` is empty).
pub fn allocate(fouts: &[f64], lim: &NbiqLimits) -> Result<usize, AllocError> {
    if fouts.is_empty() {
        return Err(AllocError("no channels to allocate".into()));
    }
    let k = fouts.len();
    let sum: f64 = fouts.iter().sum();
    let p0 = (lim.fir_load / sum + 1e-9).floor() - 1.0;
    let mut p = p0.min(lim.npairs_max as f64).max(1.0) as usize;
    while p > 1 && !fir_check(fouts, &vec![p; k], lim).2 {
        p -= 1;
    }
    if !fir_check(fouts, &vec![p; k], lim).2 {
        return Err(AllocError(format!("FIR engine: the rates {fouts:?} do not fit")));
    }
    Ok(p)
}

/// Design options (`design(fs, rate, gain, npairs, atten)` keyword
/// arguments).
#[derive(Debug, Clone, PartialEq)]
pub struct DesignOptions {
    /// Output LSBs per ADC LSB (default 8: 12-bit full scale -> 16384).
    pub gain: f64,
    /// FIR coefficient pairs; `None`: as many as the budget allows.
    pub npairs: Option<usize>,
    /// Stopband attenuation of the Kaiser window, dB (default 70).
    pub atten: f64,
    /// FIR engine clocks per second for this channel; `None`:
    /// [`NbiqLimits::fir_budget`] (all channels in use at this rate).
    /// Drivers pass `npairs` from [`allocate`].
    pub budget: Option<f64>,
}

impl Default for DesignOptions {
    fn default() -> Self {
        DesignOptions { gain: 8.0, npairs: None, atten: 70.0, budget: None }
    }
}

/// One channel's filter configuration (the `design()` dict, without finc).
#[derive(Debug, Clone, PartialEq)]
pub struct NbiqDesign {
    /// CIC decimation.
    pub r: u32,
    pub cshift: u32,
    /// FIR coefficients, `2 * npairs` of them (18-bit signed).
    pub h: Vec<i32>,
    pub oshift: u32,
    /// Output rate fs / (2R).
    pub fout: f64,
    pub npairs: usize,
}

/// Rate not reachable.
#[derive(Debug, Clone, PartialEq)]
pub struct RateError(pub String);

impl std::fmt::Display for RateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RateError {}

/// |H_cic(f)| / H_cic(0) for f in cycles per CIC output sample.
pub fn cic_resp(f: f64, r: u32, cic_n: u32) -> f64 {
    let rr = if f.abs() < 1e-12 { 1.0 } else { (PI * f).sin() / (r as f64 * (PI * f / r as f64).sin()) };
    rr.abs().powf(cic_n as f64)
}

/// FIR pairs a budget (clocks per second) allows at an output rate
/// (`npairs_for()`).
pub fn npairs_for(fout: f64, budget: f64, lim: &NbiqLimits) -> usize {
    let n = (budget / fout + 1e-9).floor() - 1.0;
    n.min(lim.npairs_max as f64).max(1.0) as usize
}

/// Kaiser beta for an attenuation (the model's formula).
pub fn kaiser_beta(atten: f64) -> f64 {
    if atten > 50.0 {
        0.1102 * (atten - 8.7)
    } else {
        0.5842 * (atten - 21.0).powf(0.4) + 0.07886 * (atten - 21.0)
    }
}

/// The CIC decimation for a rate: `round(fs / (2 rate))`, checked.
pub fn decimation_for(fs: f64, rate: f64, lim: &NbiqLimits) -> Result<u32, RateError> {
    let r = (fs / (2.0 * rate)).round_ties_even();
    if !(lim.r_min as f64..=lim.r_max as f64).contains(&r) || (fs / (2.0 * r) - rate).abs() > 1e-6 * rate {
        return Err(RateError(format!(
            "rate {rate} is not fs/(2R) with R in {}..{}",
            lim.r_min, lim.r_max
        )));
    }
    Ok(r as u32)
}

/// Channel parameters for output rate `rate` = fs / (2R) (`design(fs,
/// rate, gain, npairs, atten, budget)`):
/// CIC-compensated Kaiser-windowed lowpass, cutoff at fout / 2.
pub fn design(fs: f64, rate: f64, opt: &DesignOptions, lim: &NbiqLimits) -> Result<NbiqDesign, RateError> {
    let r = decimation_for(fs, rate, lim)?;
    let fout = fs / (2.0 * r as f64);
    let np = match opt.npairs {
        Some(n) if n > 0 => n,
        _ => npairs_for(fout, opt.budget.unwrap_or(lim.fir_budget), lim),
    };
    let ntaps = 2 * np;
    let g = (r as f64).powi(lim.cic_n as i32); // exact: R^N < 2^53
    let cshift = ((lim.cic_n as f64 * (r as f64).log2()).ceil() as i64 - 6).max(0) as u32;
    let c = (ntaps as f64 - 1.0) / 2.0;
    const NG: usize = 4096;
    let fgrid: Vec<f64> = (0..NG).map(|k| (k as f64 + 0.5) / NG as f64 * 0.25).collect();
    let d: Vec<f64> = fgrid.iter().map(|&f| 1.0 / cic_resp(f, r, lim.cic_n)).collect();
    let w2pi_f: Vec<f64> = fgrid.iter().map(|&f| 2.0 * PI * f).collect();
    let mut row = vec![0.0f64; NG];
    let win = kaiser(ntaps, kaiser_beta(opt.atten));
    let mut h: Vec<f64> = (0..ntaps)
        .map(|i| {
            let n = i as f64 - c;
            for k in 0..NG {
                row[k] = d[k] * (w2pi_f[k] * n).cos();
            }
            2.0 * pairwise_sum(&row) * (0.25 / NG as f64) * win[i]
        })
        .collect();
    let s = pairwise_sum(&h);
    for v in h.iter_mut() {
        *v /= s;
    }
    let hmax = h.iter().fold(f64::NEG_INFINITY, |m, v| m.max(v.abs()));
    let hsum = opt.gain / (4.0 * g / 2f64.powi(cshift as i32));
    let oshift = ((((1u32 << 17) as f64) * 0.95 / (hmax * hsum)).log2().floor() as i64).clamp(0, 47) as u32;
    let scale = 2f64.powi(oshift as i32);
    let hq = h.iter().map(|&v| (v * hsum * scale).round_ties_even() as i32).collect();
    Ok(NbiqDesign { r, cshift, h: hq, oshift, fout, npairs: np })
}

/// The first core version with eight channels and the ring address
/// RING_BASE + (WPTR & RING_MASK) (2.0: RING_BASE | ..., so each ring had
/// to be aligned to its size).
pub const VERSION_2_1: u32 = 0x0002_0100;

/// Ring of a channel: offset in the ring buffer map, size (a power of two).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    pub off: usize,
    pub size: u32,
}

/// The channels' rings in the buffer map (`buf_size` bytes at physical
/// address `phys`) of a 2.x core with `nch` channels (`version`: the
/// core's VERSION).
///
/// 2.1 (as `nbiq.c`): Q = the largest power of two <= buffer / 16;
/// channels 0..3 a ring of Q at c Q, channel 4 (put the widest channel
/// there) one of 8 Q at 4 Q, channels 5..7 one of Q at (c + 7) Q; the
/// last Q is spare. The 4 MB buffer: 256 KB rings, channel 4 2 MB.
///
/// 2.0: Q = the largest power of two <= buffer / 8, channels 0..3 Q at
/// c Q, channel 4 up to 4 Q at 4 Q, each halved until its physical
/// address is aligned to its size (the 2.0 address rule). The 4 MB buffer
/// at 0x3EB00000: 512 KB rings, channel 4 1 MB at 0x3ED00000 (2 MB there
/// was not aligned: its upper half overwrote the lower one).
pub fn ring_layout(buf_size: usize, phys: u64, version: u32, nch: usize) -> Result<Vec<RingLayout>, String> {
    let small = || format!("nbiq: ring buffer of {buf_size} bytes too small");
    let mut q = 4096usize;
    if version >= VERSION_2_1 {
        if nch > 8 {
            return Err(format!("nbiq: no ring layout for {nch} channels"));
        }
        while q * 32 <= buf_size {
            q *= 2;
        }
        if q * 16 > buf_size {
            return Err(small());
        }
        return Ok((0..nch)
            .map(|c| match c {
                0..=3 => RingLayout { off: c * q, size: q as u32 },
                4 => RingLayout { off: 4 * q, size: 8 * q as u32 },
                _ => RingLayout { off: (c + 7) * q, size: q as u32 },
            })
            .collect());
    }
    if nch > 5 {
        return Err(format!("nbiq: no 2.0 ring layout for {nch} channels"));
    }
    while q * 16 <= buf_size {
        q *= 2;
    }
    if q * 8 > buf_size {
        return Err(small());
    }
    (0..nch)
        .map(|c| {
            let (off, mut size) = if c < 4 { (c * q, q) } else { (4 * q, 4 * q) };
            while (phys + off as u64) % size as u64 != 0 && size > 4096 {
                size /= 2;
            }
            if (phys + off as u64) % size as u64 != 0 {
                return Err(format!("nbiq: ring of channel {c} at {:#x} not aligned", phys + off as u64));
            }
            Ok(RingLayout { off, size: size as u32 })
        })
        .collect()
}

/// NCO step for a channel `foff` Hz from the LO (`finc_for()`).
pub fn finc_for(foff: f64, fs: f64) -> u32 {
    ((foff / fs * 4294967296.0).round_ties_even() as i64) as u32
}

/// The NCO's quarter-wave table, `round(32767 sin(pi/2 (k + 0.5) / 1024))`.
pub fn lut() -> Vec<i32> {
    (0..LUT_N)
        .map(|k| (LUT_AMP as f64 * (PI / 2.0 * (k as f64 + 0.5) / LUT_N as f64).sin()).round_ties_even() as i32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn design_basic() {
        let lim = NbiqLimits::default();
        let d = design(12e6, 48e3, &DesignOptions::default(), &lim).unwrap();
        assert_eq!(d.r, 125);
        assert_eq!(d.npairs, 127);
        assert_eq!(d.h.len(), 254);
        assert!(d.h.iter().all(|&c| c.abs() < 1 << 17));
        let d = design(12e6, 1e6, &DesignOptions::default(), &lim).unwrap();
        assert_eq!(d.npairs, 10); // 0.9 * 100 MHz / 8 / 1 MHz - 1
        let opt = DesignOptions { budget: Some(lim.budget_for(1)), ..Default::default() };
        assert_eq!(design(12e6, 1e6, &opt, &lim).unwrap().npairs, 89);
        let (load, _, ok) = fir_check(&[48e3; 4], &[127; 4], &lim);
        assert!(ok && load < 0.3);
        assert!(design(12e6, 333e3, &DesignOptions::default(), &lim).is_err());
        assert_eq!(finc_for(-3e6, 12e6), 0xC000_0000);
    }

    #[test]
    fn allocate_station_plan() {
        let lim = NbiqLimits::default();
        // 7 x 48 k + 600 k: the station's plan (nbiq -P: npairs 95 load 0.898560 jq 12)
        let mut f = vec![48e3; 7];
        f.insert(4, 600e3);
        assert_eq!(allocate(&f, &lim), Ok(95));
        let (load, jq, ok) = fir_check(&f, &[95; 8], &lim);
        assert!(ok && (load - 0.89856).abs() < 1e-9 && jq == 12, "{load} {jq}");
        // 2.0 cores: 4 x 48 k + 600 k
        assert_eq!(allocate(&[48e3, 48e3, 48e3, 48e3, 600e3], &lim), Ok(112));
        // the sample-buffer bound lowers P (600 k + 48 k: 127 -> 126)
        assert_eq!(allocate(&[600e3, 48e3], &lim), Ok(126));
        assert_eq!(allocate(&[48e3; 8], &lim), Ok(127));
        assert!(allocate(&[], &lim).is_err());
        assert!(allocate(&[6e6; 16], &lim).is_err());
    }

    #[test]
    fn layouts() {
        let phys = 0x3EB0_0000u64;
        // 2.1: 256 KB rings, channel 4's 2 MB at +1 MB, 5..7 after it
        let l = ring_layout(4 << 20, phys, VERSION_2_1, 8).unwrap();
        assert_eq!(l[1], RingLayout { off: 256 << 10, size: 256 << 10 });
        assert_eq!(l[4], RingLayout { off: 1 << 20, size: 2 << 20 });
        assert_eq!(l[5], RingLayout { off: 3 << 20, size: 256 << 10 });
        assert_eq!(l[7].off + l[7].size as usize, (4 << 20) - (256 << 10));
        // 2.0: 512 KB rings; channel 4 at 0x3ED00000 gets 1 MB (aligned)
        let l = ring_layout(4 << 20, phys, 0x0002_0000, 5).unwrap();
        assert_eq!(l[3], RingLayout { off: 3 * (512 << 10), size: 512 << 10 });
        assert_eq!(l[4], RingLayout { off: 2 << 20, size: 1 << 20 });
        assert!(l.iter().all(|r| (phys + r.off as u64) % r.size as u64 == 0));
        // a buffer aligned to 2 MB keeps the 2 MB ring
        assert_eq!(ring_layout(4 << 20, 0x3E80_0000, 0x0002_0000, 5).unwrap()[4].size, 2 << 20);
        assert!(ring_layout(32 << 10, phys, VERSION_2_1, 8).is_err());
        assert!(ring_layout(4 << 20, phys, 0x0002_0000, 8).is_err());
    }
}
