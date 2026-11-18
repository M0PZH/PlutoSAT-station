//! DVB-S2 RX core set-up and data/status handling, port of the
//! computations in `dvbs2/sw/dvbs2_rx.c` (and the constants of
//! `dvbs2/model/rxfixed.py` it hard-codes).
//!
//! What the tool loads into the core (`dvbs2/rtl/dvbs2_rx_axi.sv`), see
//! [`RxSetup`]:
//!
//! | register | value |
//! |---|---|
//! | MODCOD | `modcod | pilots << 8 | short << 9` (short: VERSION >= 0x0002_0100) |
//! | GOLD_XA / GOLD_XB | Gold code x states |
//! | DDC_FINC | `llround(-offset / fs * 2^32)` |
//! | DDC_CFG | `D | ntaps << 8 | shift << 24` (FIR decimation, taps, output shift) |
//! | DDC_CIC (VERSION >= 0x0001_0100 only) | `(R if R > 1 else 0) | cic_shift << 8` |
//! | DDC_CADDR = 0, DDC_CDATA x ntaps | DDC lowpass, 18-bit words |
//! | RRC_CADDR = 0, RRC_CDATA x 32*32 | RRC bank, 32 phases x 32 slots (25 used) |
//! | TIMING_GAINS | `kp | ki << 16` |
//! | FS_THRESH, PLL_KP, PLL_KI, LDPC_MAX_IT | constants / iterations |
//!
//! The DDC decimates by R x D: an optional 3-stage CIC (R = 2..32) and a
//! polyphase FIR (D), see [`ddc_split`] / [`ddc_config`] (=
//! `rxfixed.ddc_split` / `ddc_config`). A core older than [`VERSION_CIC`]
//! has no CIC: decimations that need one must be refused there
//! ([`RxSetup::needs_cic`]), and DDC_CIC must not be written.
//!
//! The BBFRAMEs come back as one 8192-byte DMA packet each:
//! [`PacketHeader`] and [`FrameTracker`] do what the tool's main loop does
//! with them. [`RxStatus`] decodes the status registers as the status line.

use super::{gold_init, llround_u32, rrc, ConfigError, GOLD_CODES};
use crate::bbframe::{BadHeader, BbDeframer};
use crate::modcod::Modcod;
use crate::numpy::bessel_i0_series;
use crate::TS_LEN;
use std::f64::consts::PI;

/// Core ID register value ("DVR2").
pub const CORE_ID: u32 = 0x4456_5232;
pub const CTRL_ENABLE: u32 = 1 << 0;
pub const CTRL_RESET: u32 = 1 << 1;

/// Defaults of rtl/gen/dvbs2_rx_pkg.sv as hard-coded in dvbs2_rx.c
/// (equal to [`timing_gains`]`(0.002)`, [`pll_gains`]`(0.002)`,
/// [`fs_threshold`]`(0.2)`).
pub const TIMING_KP: u32 = 1394;
pub const TIMING_KI: u32 = 952;
pub const PLL_KP: u32 = 227248;
pub const PLL_KI: u32 = 77567;
pub const FS_THRESH: u32 = 324444;

/// One DMA packet per BBFRAME.
pub const PKT_BYTES: usize = 8192;
/// RRC bank: phases, taps per phase, slots per phase in the core.
pub const RRC_NPH: usize = 32;
pub const RRC_NT: usize = 25;
pub const RRC_SLOTS: usize = 32;
/// DDC taps per decimation step and maximum length.
pub const DDC_TPP: usize = 12;
pub const DDC_NMAX: usize = 512;
/// Maximum ADC rate.
pub const FS_MAX: f64 = 61.44e6;
/// The system's fixed ADC rate (shared with nbiq and the spectrum core).
pub const FS_SYSTEM: f64 = 12e6;
/// DDC split rules (`rxfixed.ddc_split`): the FIR alone up to this
/// decimation, unless the CIC path gives a FIR decimation >= D_GOOD;
/// above it the CIC path needs D >= DMIN.
pub const DDC_FIR_ONLY_MAX: u32 = 32;
pub const DDC_CIC_D_GOOD: u32 = 8;
pub const DDC_CIC_DMIN: u32 = 4;
/// FIR after the CIC: taps per decimation step, Kaiser beta.
pub const DDC_CIC_TPP: usize = 16;
pub const DDC_CIC_BETA: f64 = 8.0;
/// CIC stages and largest decimation.
pub const CIC_N: u32 = 3;
pub const CIC_RMAX: u32 = 32;
/// Largest total decimation R x D.
pub const DEC_MAX: u32 = CIC_RMAX * DDC_FIR_ONLY_MAX;
/// First core version with the CIC (VERSION register).
pub const VERSION_CIC: u32 = 0x0001_0100;
/// First core version whose TIMING_INTEG takes a start value (written
/// before the soft reset): the timing loop starts at the rate offset.
pub const VERSION_TIMING_INTEG: u32 = 0x0001_0200;
/// First core version with the PLS decoder (PLS_* registers 0xB8..0xD8;
/// older cores read 0 there).
pub const VERSION_PLS: u32 = 0x0001_0200;
/// First core version with two receive slots (VERSION 0x0002_0000, register
/// map v2: slot s's bank at 0x100 s holds the 1.x map for the slot, the
/// shared registers are at 0x200; packet header bit 55 = slot; the DDR LLR
/// queue always in the path, off until LLRQ_BASE is set).
pub const VERSION_SLOTS: u32 = 0x0002_0000;
/// First core version with 8PSK (MODCOD 12..17) and short FECFRAMEs
/// (MODCOD.SHORT, packet header bit 38 SHORT; VERSION 0x0002_0100).
pub const VERSION_8PSK: u32 = 0x0002_0100;
/// The first major version after the two-slot map this code knows.
pub const VERSION_UNKNOWN: u32 = 0x0003_0000;
/// The symbol rates of the slots together at most (dvbs2-rx
/// `SR_TOTAL_MAX`: the shared timing engine takes 42 clocks per symbol of
/// either slot; a long run at 2.33 MBd overflows, 2.27 MBd is the practical
/// total, docs/rx2_design.md 5.5).
pub const SYM_RATE_TOTAL_MAX: f64 = 2.28e6;
/// Frames per slot ring of the LLR queue (LLRQ_CFG.NFR, the reset value).
pub const LLRQ_FRAMES: u32 = 16;

/// Receive slots of a core of this VERSION: 2 from 2.0, else 1 (0 for a
/// major version this code does not know).
pub fn core_slots(version: u32) -> usize {
    match version {
        v if v >= VERSION_UNKNOWN => 0,
        v if v >= VERSION_SLOTS => 2,
        _ => 1,
    }
}

/// Whether a core of this VERSION receives the code: QPSK normal frames
/// always, 8PSK and short frames from [`VERSION_8PSK`].
pub fn core_receives(version: u32, m: Modcod) -> bool {
    m.basic() || version >= VERSION_8PSK
}

/// LDPC decoder clocks per iteration per code rate (q x S sub-steps of
/// 2 deg + 14, dvbs2_ldpc_dec.sv; dvbs2_rx.c `ldpc_clk_it[0]`).
pub const LDPC_CLK_IT: [u32; 11] = [59400, 57600, 56160, 50400, 51840, 40800, 37800, 36000, 34800, 27200, 26640];
/// The same for the short codes (the padded check degree; `ldpc_clk_it[1]`).
pub const LDPC_CLK_IT_SHORT: [u32; 10] = [15840, 14400, 14040, 14000, 12960, 10200, 9600, 8000, 8320, 6800];

/// LDPC decoder clocks per iteration of a code.
pub fn ldpc_clk_it(m: Modcod) -> u32 {
    if m.short() {
        LDPC_CLK_IT_SHORT[m.rate_index()]
    } else {
        LDPC_CLK_IT[m.rate_index()]
    }
}

/// docs/rx2_design.md 6.2 (dvbs2_rx.c `it_budget`): the LDPC iterations the
/// shared decoder can give every frame of the slots in use, each `(code,
/// pilots, symbol rate)` (95 % of the 100 MHz clock, per-frame overhead
/// Kldpc/8 + Kbch/4 + 500 clocks, short frames Kldpc + Kbch/4 + 500: the
/// BCH decoder's Chien search does 8 positions a clock, 1 for short
/// frames), 1..63.
pub fn iteration_budget(slots: &[(Modcod, bool, f64)]) -> u32 {
    let (mut ovh, mut clk) = (0.0, 0.0);
    for &(m, pilots, sr) in slots {
        let fps = sr / m.plframe_symbols(pilots) as f64;
        ovh += fps * (m.kldpc() as f64 / if m.short() { 1.0 } else { 8.0 } + m.kbch_bytes() as f64 * 2.0 + 500.0);
        clk += fps * ldpc_clk_it(m) as f64;
    }
    let it = (0.95 * CORE_CLK - ovh) / clk;
    if it >= 63.0 {
        63
    } else if it < 1.0 {
        1
    } else {
        it as u32
    }
}

/// LLRQ_CFG as dvbs2-rx writes it for `slots` (the slots in use): 16
/// frames per slot ring; while more than slots + 1 frames wait (QHI),
/// frames stop at the [`iteration_budget`] (MAX_IT_LO).
pub fn llrq_cfg(slots: &[(Modcod, bool, f64)]) -> u32 {
    LLRQ_FRAMES | ((slots.len() as u32 + 1) & 0x3F) << 8 | (iteration_budget(slots) & 0x3F) << 16
}

/// PLS_CFG grid step written with `--pls-grid` (turns x 2^16 per symbol,
/// ~0.004 cycles/symbol, the reset value).
pub const PLS_GRID_STEP: u32 = 262;
/// Largest PLS grid half width H (PLS_CFG.H, 6 bits).
pub const PLS_GRID_MAX: u32 = 63;

/// Start value of the timing integrator (TIMING_INTEG, Q.24 samples per
/// symbol): `round(2 (nominal / actual - 1) 2^24)`, nominal = the exact
/// rate of the decimation fs / (2 dec), actual = the rate asked for (the
/// transmitter's): 333000 at decimation 18 gives +33588.
pub fn timing_integ0(nominal: f64, actual: f64) -> i32 {
    if !(actual > 0.0 && nominal > 0.0) {
        return 0;
    }
    (2.0 * (nominal / actual - 1.0) * 16_777_216.0).round() as i32
}
/// Core clock (sys_cpu_clk); the DDC's speed limit derives from it.
pub const CORE_CLK: f64 = 100e6;

/// Frame sync state names (FS_STATE & 3).
pub const FS_STATES: [&str; 4] = ["search", "check", "locked", "?"];

/// RRC matched filter at 2 samples/symbol, 32 fractional-delay phases of
/// 25 taps (slots 25..31 zero), Q16 (`rrc_bank()` of dvbs2_rx.c, equal to
/// `rxfixed.timing_coefs()`). `bank[k][j]`, phase k delays by k/32 sample.
pub fn rrc_bank(a: f64) -> [[i32; RRC_SLOTS]; RRC_NPH] {
    let n = 2 * RRC_NPH * 12 + 1;
    let h: Vec<f64> = (0..n).map(|i| rrc((i as f64 - (n as f64 - 1.0) / 2.0) / (2 * RRC_NPH) as f64, a)).collect();
    let mut e = 0.0;
    let mut i = 0;
    while i < n {
        e += h[i] * h[i];
        i += RRC_NPH;
    }
    let e = e.sqrt();
    let mut c = [[0i32; RRC_SLOTS]; RRC_NPH];
    for (k, row) in c.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            let i = k + RRC_NPH * j;
            *v = if j < RRC_NT && i < n { (h[i] / e * 65536.0).round_ties_even() as i32 } else { 0 };
        }
    }
    c
}

/// DDC lowpass for decimation `dec` to 2 samples/symbol: Kaiser-windowed
/// sinc (beta 5.65), `dec * 12` taps, sum 2^16 (`ddc_coefs()` of
/// dvbs2_rx.c = `rxfixed.ddc_coefs()`). `dec == 1` gives `[65536, 0]`.
pub fn ddc_coefs(dec: usize) -> Vec<i32> {
    if dec <= 1 {
        return vec![65536, 0];
    }
    let n = dec * DDC_TPP;
    let fc = 1.0 / (2 * dec) as f64;
    let beta = 5.65;
    let i0b = bessel_i0_series(beta);
    let mut s = 0.0;
    let h: Vec<f64> = (0..n)
        .map(|i| {
            let k = i as f64 - (n as f64 - 1.0) / 2.0;
            let x = 2.0 * i as f64 / (n as f64 - 1.0) - 1.0;
            let w = bessel_i0_series(beta * (1.0 - x * x).sqrt()) / i0b;
            let sinc = if k == 0.0 { 1.0 } else { (PI * 2.0 * fc * k).sin() / (PI * 2.0 * fc * k) };
            let v = 2.0 * fc * sinc * w;
            s += v;
            v
        })
        .collect();
    h.iter().map(|&v| (v / s * 65536.0).round_ties_even() as i32).collect()
}

/// Default decimation of the tool: ADC rate >= 2.1 MS/s.
pub fn default_decimation(sym_rate: f64) -> u32 {
    let mut dec = ((2.1e6 / (2.0 * sym_rate)).ceil() as i64).max(1) as u32;
    // the next decimation the DDC supports
    while dec < DEC_MAX && ddc_split(dec).is_none() {
        dec += 1;
    }
    dec
}

/// `(R, D)` for a total decimation (`rxfixed.ddc_split`): the CIC with the
/// smallest R in 2..=32 dividing `dec` with D = dec / R <= 32, if D >= 8
/// (or, above 32, D >= 4); else the FIR alone `(1, dec)` up to 32; else
/// not supported.
pub fn ddc_split(dec: u32) -> Option<(u32, u32)> {
    let r = (2..=CIC_RMAX).find(|&k| dec.is_multiple_of(k) && dec / k <= DDC_FIR_ONLY_MAX);
    let d = r.map(|r| dec / r).unwrap_or(0);
    if d >= DDC_CIC_D_GOOD || (dec > DDC_FIR_ONLY_MAX && d >= DDC_CIC_DMIN) {
        return Some((r.unwrap(), d));
    }
    if (1..=DDC_FIR_ONLY_MAX).contains(&dec) {
        return Some((1, dec));
    }
    None
}

/// CIC output shift: `max(0, bitlen(R^3 - 1) - 5)`.
pub fn cic_shift_for(r: u32) -> u32 {
    let v = r * r * r - 1;
    let bits = 32 - v.leading_zeros();
    bits.saturating_sub(5)
}

/// FIR after the CIC (float, sum 1), `ddc_cic_fir()` of dvbs2_rx.c (=
/// `rxfixed.ddc_cic_fir`): Kaiser-windowed (beta 8, series I0) lowpass,
/// cutoff 1/(2D), ideal response 1 + c f^2 compensating the CIC droop,
/// D * 16 taps.
pub fn ddc_cic_fir(r: u32, d: u32) -> Vec<f64> {
    let n = d as usize * DDC_CIC_TPP;
    let fc = 1.0 / (2 * d) as f64;
    let c = CIC_N as f64 * PI * PI * (1.0 - 1.0 / (r as f64 * r as f64)) / 6.0;
    let i0b = bessel_i0_series(DDC_CIC_BETA);
    let mut s = 0.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let k = i as f64 - (n as f64 - 1.0) / 2.0;
            let w = 2.0 * PI * k;
            let (g, sinc) = if k == 0.0 {
                (2.0 * fc * fc * fc / 3.0, 2.0 * fc)
            } else {
                (
                    2.0 * (fc * fc * (w * fc).sin() / w + 2.0 * fc * (w * fc).cos() / (w * w) - 2.0 * (w * fc).sin() / (w * w * w)),
                    (w * fc).sin() / (PI * k),
                )
            };
            let x = 2.0 * i as f64 / (n as f64 - 1.0) - 1.0;
            let win = bessel_i0_series(DDC_CIC_BETA * (1.0 - x * x).sqrt()) / i0b;
            let v = (sinc + c * g) * win;
            s += v;
            v
        })
        .collect();
    for v in h.iter_mut() {
        *v /= s;
    }
    h
}

/// DDC settings for a total decimation (`ddc_config()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdcConfig {
    /// CIC decimation (1: no CIC).
    pub r: u32,
    /// FIR decimation.
    pub d: u32,
    pub cic_shift: u32,
    /// FIR output shift (DDC_CFG bits 31:24).
    pub shift: u32,
    pub coefs: Vec<i32>,
}

impl DdcConfig {
    /// Total decimation R x D.
    pub fn decim(&self) -> u32 {
        self.r * self.d
    }

    /// DDC_CFG value.
    pub fn cfg_word(&self) -> u32 {
        self.d | (self.coefs.len() as u32) << 8 | self.shift << 24
    }

    /// DDC_CIC value.
    pub fn cic_word(&self) -> u32 {
        (if self.r > 1 { self.r } else { 0 }) | self.cic_shift << 8
    }

    /// The DDC keeps up (`ddc_fast_enough()`): one input sample per 2
    /// clocks, an output per ntaps/2 clocks, 5 % margin.
    pub fn fast_enough(&self, fs: f64) -> bool {
        let dec = self.r as f64 * self.d as f64;
        fs <= 0.95 * CORE_CLK / 2.0 && fs * (self.coefs.len() / 2) as f64 / dec <= 0.95 * CORE_CLK
    }
}

/// DDC configuration for a total decimation and gain 2^gain_log2
/// (`ddc_config()` of dvbs2_rx.c = `rxfixed.ddc_config`). FIR alone: the
/// [`ddc_coefs`] lowpass, shift 16 - gain_log2. With the CIC:
/// [`ddc_cic_fir`] scaled to sum 2^shift 2^gain_log2 / (R^3 / 2^cic_shift)
/// with the largest shift keeping every coefficient below 2^17.
pub fn ddc_config(dec: u32, gain_log2: u32) -> Option<DdcConfig> {
    let (r, d) = ddc_split(dec)?;
    if r == 1 {
        return Some(DdcConfig { r, d, cic_shift: 0, shift: 16 - gain_log2, coefs: ddc_coefs(d as usize) });
    }
    let cs = cic_shift_for(r);
    let scale = (1u32 << gain_log2) as f64 * (1u32 << cs) as f64 / (r as f64 * r as f64 * r as f64);
    let h = ddc_cic_fir(r, d);
    let mx = h.iter().fold(0.0f64, |m, v| m.max(v.abs())) * scale;
    let mut shift = 0;
    while shift < 31 && mx * 2f64.powi(shift as i32 + 1) < ((1 << 17) - 1) as f64 {
        shift += 1;
    }
    let coefs = h.iter().map(|&v| (v * scale * 2f64.powi(shift as i32)).round_ties_even() as i32).collect();
    Some(DdcConfig { r, d, cic_shift: cs, shift, coefs })
}

/// Second-order loop gains `(kp, ki)` for a normalised bandwidth
/// (`rxfixed.loop_gains`).
pub fn loop_gains(bw: f64, zeta: f64) -> (f64, f64) {
    let theta = bw / (zeta + 0.25 / zeta);
    let d = 1.0 + 2.0 * zeta * theta + theta * theta;
    (4.0 * zeta * theta / d, 4.0 * theta * theta / d)
}

fn py_round(x: f64) -> u32 {
    x.round_ties_even() as u32
}

/// Gardner loop `(kp, ki)` words (`rxfixed.timing_gains`); 0.002 gives
/// [`TIMING_KP`], [`TIMING_KI`].
pub fn timing_gains(bw: f64) -> (u32, u32) {
    let (kp, ki) = loop_gains(bw, 1.0 / 2f64.sqrt());
    (py_round(kp / 2.0 * 2f64.powi(19)), py_round(ki / 2.0 * 2f64.powi(27)))
}

/// Symbol power target of the AGC (per axis RMS 4096).
pub const P_TARGET: u32 = 1 << 25;

/// Multiplier on the PLL's proportional gain over the bandwidth design
/// (`rxfixed.PLL_KP_MUL`): it keeps the pilots-off loop damped at low Es/N0.
pub const PLL_KP_MUL: f64 = 2.0;

/// PLL `(kp, ki)` words (`rxfixed.pll_gains`, kp times [`PLL_KP_MUL`]);
/// 0.002 gives [`PLL_KP`], [`PLL_KI`].
pub fn pll_gains(bw: f64) -> (u32, u32) {
    let (kp, ki) = loop_gains(bw, 1.0 / 2f64.sqrt());
    let unit = (P_TARGET as f64).sqrt() * 2f64.sqrt();
    let sc = 2f64.powi(32) / (2.0 * PI * unit);
    (py_round(PLL_KP_MUL * kp * sc * 2f64.powi(8)), py_round(ki * sc * 2f64.powi(16)))
}

/// Frame sync threshold for a fraction of the noiseless peak
/// (`rxfixed.fs_threshold`); 0.2 gives [`FS_THRESH`].
pub fn fs_threshold(frac: f64) -> u32 {
    let a = frac * 89.0 * (P_TARGET >> 16) as f64;
    ((a * a) as i64 >> 8) as u32
}

/// How the ADC rate is chosen (dvbs2-rx -F).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AdcRate {
    /// The system's 12 MS/s, unless [`RxParams::decim`] is given (then
    /// 2 x sym_rate x decim, as `-d` alone).
    System,
    /// `-F HZ`: decimation HZ / (2 sym_rate), an integer within 100 ppm;
    /// with `decim` too, both must agree.
    Hz(f64),
    /// `-F auto`: the lowest rate >= 2.1 MS/s with a supported decimation.
    Auto,
}

/// Parameters of a reception (the options of dvbs2-rx).
#[derive(Debug, Clone, PartialEq)]
pub struct RxParams {
    pub sym_rate: f64,
    /// ADC rate rule (default: the system's 12 MS/s).
    pub adc_rate: AdcRate,
    /// ADC samples per 2 symbols (`-d`), 1..=1024 where [`ddc_split`]
    /// supports it.
    pub decim: Option<u32>,
    pub modcod: Modcod,
    pub pilots: bool,
    pub rolloff: f64,
    pub gold: u32,
    /// Signal offset from the LO, removed by the DDC NCO, Hz.
    pub offset_hz: f64,
    /// DDC gain 2^N, 0..=8 (default 4).
    pub ddc_gain: u32,
    /// LDPC iterations 1..=63 (default 30).
    pub iterations: u32,
    /// The rate the signal really has when `sym_rate` was snapped to the
    /// decimation's exact rate (plutosatd: within 0.5 %); sets
    /// [`RxSetup::timing_integ0`]. None: the exact rate.
    pub requested_rate: Option<f64>,
    /// PLS decoder frequency grid half width H (`--pls-grid`, 0..=63;
    /// hypotheses -H..H x 0.004 cycles/symbol). None: the core's reset
    /// value (32). Only for cores with VERSION >= [`VERSION_PLS`].
    pub pls_grid: Option<u32>,
}

impl Default for RxParams {
    fn default() -> Self {
        RxParams {
            sym_rate: 500e3,
            adc_rate: AdcRate::System,
            decim: None,
            modcod: Modcod::DEFAULT,
            pilots: false,
            rolloff: 0.35,
            gold: 0,
            offset_hz: 0.0,
            ddc_gain: 4,
            iterations: 30,
            requested_rate: None,
            pls_grid: None,
        }
    }
}

/// Everything dvbs2-rx writes to the core and the AD9363.
#[derive(Debug, Clone, PartialEq)]
pub struct RxSetup {
    /// Total decimation R x D.
    pub decim: u32,
    /// The exact symbol rate: fs / (2 decim) when an ADC rate is in effect
    /// (the 12 MS/s default or `AdcRate::Hz`), else the requested one. Use
    /// it for the status (frequency offset) and the banner, as dvbs2-rx does.
    pub sym_rate: f64,
    /// ADC sample rate (in_voltage_sampling_frequency): the ADC rate in
    /// effect, or 2 * sym_rate * decim with `decim` alone / `AdcRate::Auto`.
    pub fs: f64,
    /// CIC decimation (1: none), FIR decimation, CIC and FIR shifts.
    pub cic_r: u32,
    pub fir_d: u32,
    pub cic_shift: u32,
    pub ddc_shift: u32,
    /// AD9363 RF bandwidth `max(sym_rate * (1 + rolloff) * 1.2, 200e3)`,
    /// `None` at the system rate (12 MS/s: the analog filter is shared with
    /// nbiq and the spectrum core; leave it alone).
    pub rf_bandwidth: Option<f64>,
    pub modcod_reg: u32,
    pub gold_xa: u32,
    pub gold_xb: u32,
    pub ddc_finc: u32,
    pub ddc_cfg: u32,
    /// DDC_CIC value; write it only to cores with VERSION >= [`VERSION_CIC`].
    pub ddc_cic: u32,
    /// Signed DDC coefficients and their 18-bit words.
    pub ddc_coefs: Vec<i32>,
    pub ddc_words: Vec<u32>,
    /// Signed RRC bank and the 32 * 32 RRC_CDATA words in load order.
    pub rrc_bank: [[i32; RRC_SLOTS]; RRC_NPH],
    pub rrc_words: Vec<u32>,
    pub timing_gains: u32,
    pub fs_thresh: u32,
    pub pll_kp: u32,
    pub pll_ki: u32,
    pub ldpc_max_it: u32,
    /// TIMING_INTEG start value ([`timing_integ0`]; 0 without a requested
    /// rate); write it only to cores with VERSION >= [`VERSION_TIMING_INTEG`].
    pub timing_integ0: i32,
    /// PLS_CFG value `H | 262 << 16` when a grid was given; write it only to
    /// cores with VERSION >= [`VERSION_PLS`].
    pub pls_cfg: Option<u32>,
}

impl RxParams {
    /// Compute the register values, with dvbs2-rx's rules and checks (its
    /// messages; all are exit code 2 there).
    pub fn setup(&self) -> Result<RxSetup, ConfigError> {
        let mut sr = self.sym_rate;
        // adc: > 0 explicit / system rate, 0 none (-d alone or auto)
        let adc = match (self.adc_rate, self.decim) {
            (AdcRate::System, Some(_)) => 0.0,
            (AdcRate::System, None) => FS_SYSTEM,
            (AdcRate::Hz(f), _) => f,
            (AdcRate::Auto, _) => 0.0,
        };
        // -d 0 is "not given" in the tool
        let decim = self.decim.filter(|&d| d > 0);
        let adc = if decim.is_none() && self.adc_rate == AdcRate::System { FS_SYSTEM } else { adc };
        let mut dec: i64 = decim.map(|d| d as i64).unwrap_or(0);
        if adc > 0.0 && dec == 0 {
            dec = (adc / (2.0 * sr)).round() as i64;
            if dec < 1 || (2.0 * sr * dec as f64 - adc).abs() > 1e-4 * adc {
                return Err(ConfigError(format!(
                    "the ADC rate {adc:.0} is not 2 x {sr:.0} S/s x an integer (-F auto: choose one)"
                )));
            }
        }
        if dec == 0 {
            dec = default_decimation(sr) as i64;
        }
        let mut fs = 2.0 * sr * dec as f64;
        if adc > 0.0 {
            if (fs - adc).abs() > 1e-4 * adc {
                return Err(ConfigError(format!("-d {dec} and -F {adc:.0} disagree (ADC rate {fs:.0})")));
            }
            // the ADC runs at the given rate (12 MS/s by default); the
            // symbol rate is the exact fs / (2 dec), e.g. 33333.33 for 33333
            fs = adc;
            sr = fs / (2.0 * dec as f64);
        }
        let cfg = (1..=DEC_MAX as i64).contains(&dec).then(|| ddc_config(dec as u32, self.ddc_gain.min(16))).flatten();
        let cfg = match cfg {
            Some(c)
                if fs <= FS_MAX
                    && self.ddc_gain <= 8
                    && (1..=63).contains(&self.iterations)
                    && self.gold < GOLD_CODES
                    && self.pls_grid.is_none_or(|h| h <= PLS_GRID_MAX) =>
            {
                c
            }
            _ => return Err(ConfigError(format!("bad parameters (decimation {dec}, ADC rate {fs:.0})"))),
        };
        if !cfg.fast_enough(fs) {
            return Err(ConfigError(format!(
                "the DDC is too slow for an ADC rate of {fs:.0} S/s with decimation {dec} ({} taps)",
                cfg.coefs.len()
            )));
        }
        let bank = rrc_bank(self.rolloff);
        let (xa, xb) = gold_init(self.gold);
        Ok(RxSetup {
            decim: dec as u32,
            sym_rate: sr,
            cic_r: cfg.r,
            fir_d: cfg.d,
            cic_shift: cfg.cic_shift,
            ddc_shift: cfg.shift,
            fs,
            rf_bandwidth: ((fs - FS_SYSTEM).abs() > 1.0).then(|| (sr * (1.0 + self.rolloff) * 1.2).max(200e3)),
            modcod_reg: self.modcod.modcod() | (self.pilots as u32) << 8 | (self.modcod.short() as u32) << 9,
            gold_xa: xa,
            gold_xb: xb,
            ddc_finc: llround_u32(-self.offset_hz / fs * 4294967296.0),
            ddc_cfg: cfg.cfg_word(),
            ddc_cic: cfg.cic_word(),
            ddc_words: cfg.coefs.iter().map(|&c| c as u32 & 0x3FFFF).collect(),
            ddc_coefs: cfg.coefs,
            rrc_words: bank.iter().flatten().map(|&c| c as u32 & 0x3FFFF).collect(),
            rrc_bank: bank,
            timing_integ0: self.requested_rate.map(|a| timing_integ0(sr, a)).unwrap_or(0),
            timing_gains: TIMING_KP | TIMING_KI << 16,
            fs_thresh: FS_THRESH,
            pll_kp: PLL_KP,
            pll_ki: PLL_KI,
            ldpc_max_it: self.iterations,
            pls_cfg: self.pls_grid.map(|h| h | PLS_GRID_STEP << 16),
        })
    }
}

impl RxSetup {
    /// This set-up uses the CIC: refuse it on a core with VERSION <
    /// [`VERSION_CIC`].
    pub fn needs_cic(&self) -> bool {
        self.cic_r > 1
    }

    /// The code needs a core with 8PSK and short frames ([`VERSION_8PSK`]):
    /// MODCOD 12..17 or MODCOD.SHORT.
    pub fn needs_8psk(&self) -> bool {
        self.modcod_reg & 0x1F >= 12 || self.modcod_reg & MODCOD_SHORT != 0
    }

    /// Check against the core's VERSION register (dvbs2-rx's messages).
    pub fn check_version(&self, version: u32) -> Result<(), ConfigError> {
        if self.needs_8psk() && version < VERSION_8PSK {
            return Err(ConfigError(format!(
                "8PSK and short FECFRAMEs need core version >= {VERSION_8PSK:08x} (this one {version:08x})"
            )));
        }
        if self.needs_cic() && version < VERSION_CIC {
            return Err(ConfigError(format!(
                "decimation {} needs the DDC's CIC (core version {version:08x} < {VERSION_CIC:08x}: old bitstream)",
                self.decim
            )));
        }
        Ok(())
    }

    /// Whether DDC_CIC exists on a core of this version (write it then).
    pub fn has_cic_register(version: u32) -> bool {
        version >= VERSION_CIC
    }

    /// Whether a core of this VERSION takes the TIMING_INTEG start value.
    pub fn has_timing_integ(version: u32) -> bool {
        version >= VERSION_TIMING_INTEG
    }

    /// Whether a core of this VERSION has the PLS decoder.
    pub fn has_pls(version: u32) -> bool {
        version >= VERSION_PLS
    }

    /// The text `dvbs2-rx --dump-coefs` prints (32 RRC lines, the DDC
    /// line, the Gold states, "R D cic_shift shift").
    pub fn dump_coefs(&self) -> String {
        let mut s = String::new();
        for row in &self.rrc_bank {
            let v: Vec<String> = row[..RRC_NT].iter().map(|c| c.to_string()).collect();
            s += &v.join(" ");
            s.push('\n');
        }
        let v: Vec<String> = self.ddc_coefs.iter().map(|c| c.to_string()).collect();
        s += &v.join(" ");
        s.push('\n');
        s += &format!("{} {}\n", self.gold_xa, self.gold_xb);
        s += &format!("{} {} {} {}\n", self.cic_r, self.fir_d, self.cic_shift, self.ddc_shift);
        s
    }
}

// ------------------------------------------------------------------ DMA

/// First 64-bit word of an RX DMA packet (little endian in memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    /// BBFRAME length in bytes (bits 15:0).
    pub len: u16,
    /// Frame counter (bits 31:16; core 2.0: of the slot).
    pub count: u16,
    /// MODCOD (bits 36:32): the frame's own (core >= 1.5: the tag it went
    /// through the LLR queue with), before that the configured one.
    pub modcod: u8,
    /// Pilots (bit 37).
    pub pilots: bool,
    /// Short FECFRAME (bit 38; 0 before core 2.1).
    pub short: bool,
    /// LDPC iterations (bits 45:40).
    pub iterations: u8,
    /// LDPC converged (bit 48).
    pub ldpc_ok: bool,
    /// BCH codeword valid (bit 49); the tool forwards frames with this set.
    pub bch_ok: bool,
    /// Receive slot (bit 55; 0 on a 1.x core).
    pub slot: u8,
    /// Magic, 0xB5 in a valid packet (bits 63:56).
    pub magic: u8,
}

impl PacketHeader {
    pub fn from_u64(h: u64) -> PacketHeader {
        PacketHeader {
            len: h as u16,
            count: (h >> 16) as u16,
            modcod: ((h >> 32) & 0x1F) as u8,
            pilots: (h >> 37) & 1 != 0,
            short: (h >> 38) & 1 != 0,
            iterations: ((h >> 40) & 0x3F) as u8,
            ldpc_ok: (h >> 48) & 1 != 0,
            bch_ok: (h >> 49) & 1 != 0,
            slot: ((h >> 55) & 1) as u8,
            magic: (h >> 56) as u8,
        }
    }

    /// The frame's code, if the header names one the cores implement
    /// (MODCOD 1..17 and the frame size; `dvbs2_modcod_valid`).
    pub fn code(&self) -> Option<Modcod> {
        Modcod::from_code(self.modcod as u32, self.short)
    }

    /// From the first 8 bytes of a packet.
    pub fn parse(pkt: &[u8]) -> PacketHeader {
        PacketHeader::from_u64(u64::from_le_bytes(pkt[..8].try_into().unwrap()))
    }

    /// Bytes to copy out of the (uncached) DMA buffer: header + frame,
    /// rounded up to 8 (8 if the length is impossible).
    pub fn copy_bytes(&self) -> usize {
        let len = self.len as usize;
        if len + 8 <= PKT_BYTES {
            (len + 8 + 7) & !7
        } else {
            8
        }
    }
}

/// What happened to one DMA packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketResult {
    /// Frame de-adapted; this many TS packets went to the sink.
    Packets(usize),
    /// Magic or length wrong.
    BadPacket,
    /// BCH failed (the frame is dropped).
    Failed,
    /// The BBHEADER was rejected by the deframer.
    BadHeader,
}

/// The main loop of dvbs2-rx on DMA packets of one receive slot: header
/// checks (the length must be the Kbch of the header's own MODCOD and
/// frame size, as dvbs2-rx checks it), frame counter gaps, BBFRAME de-adaptation.
/// Statistics as the tool prints them.
#[derive(Clone, Default)]
pub struct FrameTracker {
    pub deframer: BbDeframer,
    have_cnt: bool,
    next_cnt: u16,
    /// Bad packets and BCH failures.
    pub bad: u64,
    /// Frames dropped in the PL (counter gaps).
    pub lost: u64,
    /// TS packets delivered.
    pub ts_packets: u64,
}

impl FrameTracker {
    pub fn new() -> FrameTracker {
        FrameTracker::default()
    }

    /// Process one DMA packet (at least [`PacketHeader::copy_bytes`] long).
    pub fn packet<S: FnMut(&[u8; TS_LEN])>(&mut self, pkt: &[u8], mut sink: S) -> PacketResult {
        let h = PacketHeader::parse(pkt);
        let kbch_bytes = h.code().map(|m| m.kbch_bytes());
        let Some(kbch_bytes) = kbch_bytes.filter(|&k| h.magic == 0xB5 && h.len as usize == k && pkt.len() >= 8 + k) else {
            self.bad += 1;
            self.deframer.gap();
            return PacketResult::BadPacket;
        };
        if self.have_cnt && h.count != self.next_cnt {
            self.lost += h.count.wrapping_sub(self.next_cnt) as u64;
            self.deframer.gap();
        }
        self.have_cnt = true;
        self.next_cnt = h.count.wrapping_add(1);
        if !h.bch_ok {
            self.bad += 1;
            self.deframer.gap();
            return PacketResult::Failed;
        }
        let mut n = 0u64;
        let r = self.deframer.frame(&pkt[8..8 + kbch_bytes], |p| {
            n += 1;
            sink(p)
        });
        self.ts_packets += n;
        match r {
            Ok(k) => PacketResult::Packets(k),
            Err(BadHeader) => PacketResult::BadHeader,
        }
    }
}

// ------------------------------------------------------------------ status

/// Raw status register values (read by plutosat-hw), names as in
/// dvbs2_rx.c (`R_...`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusRegs {
    pub fs_state: u32,
    pub fs_found: u32,
    pub fs_flywheel: u32,
    pub fs_lost: u32,
    pub freq: u32,
    pub amp: u32,
    pub energy: u32,
    pub agc_gain: u32,
    pub frames: u32,
    pub ldpc_frames: u32,
    pub ldpc_failed: u32,
    pub pkt_dropped: u32,
    pub carrier_acq: u32,
    pub carrier_retype: u32,
    pub bch: u32,
    pub raw_err: u32,
    pub raw_bits: u32,
    pub bch_biterr: u32,
    pub in_ovf: u32,
    pub ddc_dropped: u32,
    /// The PLS decoder's registers; None on a core older than
    /// [`VERSION_PLS`] (read them only there).
    pub pls: Option<PlsRegs>,
    /// The LLR queue's registers; None without the queue in use (1.x).
    pub llrq: Option<LlrqRegs>,
}

/// Raw LLR queue registers (core 2.0: shared LLRQ_STAT 0x2E8, LLRQ_AXI_ERR
/// 0x2F0, the slot bank's LLRQ_DROPPED 0xEC).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LlrqRegs {
    pub stat: u32,
    pub dropped: u32,
    pub axi_err: u32,
}

/// The LLR queue's status as the slot sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LlrqStatus {
    /// Frames through the DDR ring (both slots, wraps at 2^16).
    pub frames: u32,
    /// Frames waiting now (complete in DDR + the one being read).
    pub depth: u32,
    /// The most waiting since the receiver's reset.
    pub depth_max: u32,
    /// This slot's frames dropped because its ring was full (since the
    /// slot's reset).
    pub dropped: u32,
    /// AXI error responses.
    pub axi_errors: u32,
}

impl LlrqStatus {
    pub fn decode(r: &LlrqRegs) -> LlrqStatus {
        LlrqStatus {
            frames: r.stat >> 16,
            depth: r.stat & 0x3F,
            depth_max: (r.stat >> 8) & 0x3F,
            dropped: r.dropped & 0xFFFF,
            axi_errors: r.axi_err & 0xFFFF,
        }
    }
}

/// Raw PLS decoder registers (`R_PLS_...`, 0xB8..0xD8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlsRegs {
    pub last: u32,
    pub data: u32,
    pub freq: u32,
    pub best: u32,
    pub second: u32,
    pub diff: u32,
    pub seen: u32,
    pub skipped: u32,
}

/// Names of all 32 MODCODs as the PLS decoder reports them (dvbs2_rx.c
/// `pls_names`): 0 dummy, 1..11 QPSK, 12..17 8PSK, 18..23 16APSK, 24..28
/// 32APSK, 29..31 reserved.
pub const PLS_NAMES: [&str; 32] = [
    "dummy", "qpsk1/4", "qpsk1/3", "qpsk2/5", "qpsk1/2", "qpsk3/5", "qpsk2/3", "qpsk3/4", "qpsk4/5", "qpsk5/6",
    "qpsk8/9", "qpsk9/10", "8psk3/5", "8psk2/3", "8psk3/4", "8psk5/6", "8psk8/9", "8psk9/10", "16apsk2/3",
    "16apsk3/4", "16apsk4/5", "16apsk5/6", "16apsk8/9", "16apsk9/10", "32apsk3/4", "32apsk4/5", "32apsk5/6",
    "32apsk8/9", "32apsk9/10", "reserved29", "reserved30", "reserved31",
];

/// MODCOD register: short FECFRAMEs (core >= [`VERSION_8PSK`]).
pub const MODCOD_SHORT: u32 = 1 << 9;

/// PLS_LAST / PLS_DATA bits.
pub const PLS_PILOTS: u32 = 1 << 8;
pub const PLS_SHORT: u32 = 1 << 9;
pub const PLS_CONF: u32 = 1 << 12;
pub const PLS_CARRIER: u32 = 1 << 13;
pub const PLS_GRID: u32 = 1 << 14;
pub const PLS_VALID: u32 = 1 << 15;
/// The PLS code bits of PLS_LAST / PLS_DATA: MODCOD, pilots, short.
pub const PLS_CODE_MASK: u32 = 0x31F;

/// One PLS decode (a PLS_LAST or PLS_DATA word).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlsDecode {
    /// MODCOD 0..31 (0: dummy frame).
    pub modcod: u32,
    pub pilots: bool,
    pub short: bool,
    /// best > 2 x the best other code at the same frequency, best > 2^8.
    pub confident: bool,
    /// Decided at the carrier loop's frequency.
    pub carrier: bool,
    /// The frequency grid was searched.
    pub grid: bool,
    /// A decode since reset (else the rest is meaningless).
    pub valid: bool,
    /// Decodes (PLS_LAST) / confident data decodes (PLS_DATA), wrapping.
    pub count: u16,
}

impl PlsDecode {
    pub fn from_reg(v: u32) -> PlsDecode {
        PlsDecode {
            modcod: v & 31,
            pilots: v & PLS_PILOTS != 0,
            short: v & PLS_SHORT != 0,
            confident: v & PLS_CONF != 0,
            carrier: v & PLS_CARRIER != 0,
            grid: v & PLS_GRID != 0,
            valid: v & PLS_VALID != 0,
            count: (v >> 16) as u16,
        }
    }

    /// The code bits (MODCOD | pilots << 8 | short << 9): what two decodes
    /// must share to be "equal".
    pub fn code(&self) -> u32 {
        self.modcod | (self.pilots as u32) << 8 | (self.short as u32) << 9
    }

    /// MODCOD name ("qpsk3/4", "8psk2/3", "dummy", ...).
    pub fn name(&self) -> &'static str {
        PLS_NAMES[self.modcod as usize & 31]
    }

    /// The code, if it is one the cores implement (QPSK, 8PSK; normal or
    /// short frames).
    pub fn to_modcod(&self) -> Option<Modcod> {
        Modcod::from_code(self.modcod, self.short)
    }

    /// The code, if a receiver core receives it: with `psk8` (core >=
    /// [`VERSION_8PSK`]) QPSK and 8PSK, normal and short frames; else QPSK
    /// normal frames.
    pub fn receivable(&self, psk8: bool) -> Option<Modcod> {
        self.to_modcod().filter(|m| psk8 || m.basic())
    }

    /// Differs from the configured code / pilots (the status line's `!`).
    pub fn differs(&self, modcod: Modcod, pilots: bool) -> bool {
        self.modcod != modcod.modcod() || self.pilots != pilots || self.short != modcod.short()
    }
}

/// Decoded PLS decoder status.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlsStatus {
    /// The last decode (data or dummy header).
    pub last: PlsDecode,
    /// The last confident decode of a data header (MODCOD != 0).
    pub data: PlsDecode,
    /// Frequency of the last decode's hypothesis relative to the DDC, Hz
    /// (PLS_FREQ, +-0.002 cycles/symbol).
    pub freq_hz: f64,
    pub best: u32,
    pub second: u32,
    /// Confident data decodes whose MODCOD (or frame size) / pilots differ
    /// from the configured ones (wrapping).
    pub diff_modcod: u16,
    pub diff_pilots: u16,
    /// Bit m: a confident normal-frame decode of MODCOD m since cleared.
    pub seen: u32,
    /// Headers not decoded because the decoder was busy (wrapping).
    pub skipped: u16,
}

impl PlsStatus {
    pub fn decode(r: &PlsRegs, sym_rate: f64) -> PlsStatus {
        PlsStatus {
            last: PlsDecode::from_reg(r.last),
            data: PlsDecode::from_reg(r.data),
            freq_hz: r.freq as i32 as f64 / 4294967296.0 * sym_rate,
            best: r.best & 0x3FFFF,
            second: r.second & 0x3FFFF,
            diff_modcod: r.diff as u16,
            diff_pilots: (r.diff >> 16) as u16,
            seen: r.seen,
            skipped: r.skipped as u16,
        }
    }

    /// The signal's frequency from the DDC (Hz) by the last decode, as
    /// `dvbs2-rx --detect` reports it: the carrier's estimate (`freq_hz`
    /// of [`RxStatus`]) if the decode used it, else the decoder's
    /// hypothesis; None when the last decode was not confident.
    pub fn signal_freq_hz(&self, carrier_freq_hz: f64) -> Option<f64> {
        self.last.confident.then_some(if self.last.carrier { carrier_freq_hz } else { self.freq_hz })
    }
}

/// What [`PlsDetector`] asks its caller to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlsAction {
    /// Configure the core to this code / pilots (MODCOD register, soft
    /// reset), then call [`PlsDetector::configured`].
    Configure { modcod: Modcod, pilots: bool },
    /// Detected: [`PlsDetector::run`] equal decodes of this code (the
    /// configured one, or a code this receiver cannot demodulate).
    Detected(PlsDecode),
    /// The timeout passed without a detection.
    Timeout,
}

/// One [`PlsDetector::update`]: the new decode, if any, with its run
/// (equal decodes of the configured code, else equal decodes in a row; the
/// number `dvbs2-rx --detect` prints after "PLS ..."), and the action.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlsStep {
    pub decode: Option<(PlsDecode, u32)>,
    pub action: Option<PlsAction>,
}

/// The rule of `dvbs2-rx --detect` (dvbs2/sw/dvbs2_rx.c detect()). The
/// PLS decoder decodes every header the frame sync tags, but the frame sync
/// needs the right pilots (they set the frame length, and its correlation
/// with the other pilots' headers is weak); with them it finds the headers
/// of any MODCOD, with the wrong ones it tags symbols that are not
/// headers, whose decodes can look confident. So the core is configured to
/// a hypothesis and then to what the decodes say:
///  - a confident decode of a data header the core can receive (QPSK
///    normal frames; with [`PlsDetector::with_8psk`] (core 2.1) 8PSK and
///    short frames too) other than the configured code / pilots (the first
///    one since the core was configured, or the same one twice in a row):
///    configure the core to it;
///  - `count` equal decodes of the configured code in a row: detected;
///  - no decode of the configured code for the dwell (10 frames, at least
///    0.5 s): the other pilots;
///  - a code the receiver cannot demodulate (16APSK.., or 8PSK and short
///    frames on an older core): detected after 2 x `count` equal decodes in
///    a row.
///
/// Feed it PLS_DATA readings with the time (seconds, any origin); it counts
/// new decodes only (by the COUNT field).
#[derive(Debug, Clone)]
pub struct PlsDetector {
    count: u32,
    dwell_s: f64,
    timeout_s: f64,
    modcod: Modcod,
    pilots: bool,
    /// The core receives 8PSK and short frames (dvbs2-rx `has_8psk`).
    psk8: bool,
    n0: u16,
    /// The previous decode's code bits (0xFFFF: none since configured).
    last: u32,
    /// Equal decodes of the configured code in a row.
    n: u32,
    /// Equal decodes in a row.
    rep: u32,
    /// A decode of the configured code since configured.
    matched: bool,
    t0: f64,
    /// Configured / last decode of the configured code.
    tc: f64,
    configs: u32,
    /// The pending configuration came from a decode (the timeout is checked
    /// right after it, as detect() does).
    by_decode: bool,
}

impl PlsDetector {
    /// Time without a decode of the configured code before the other
    /// pilots are tried: 10 frames with pilots, at least 0.5 s.
    pub fn dwell_s(sym_rate: f64) -> f64 {
        (10.0 * 33282.0 / sym_rate).max(0.5)
    }

    /// Start at time `t` with the core configured to `modcod` / `pilots`
    /// and the current PLS_DATA value (decodes before it are old).
    /// `timeout_s`: f64::INFINITY for none.
    pub fn new(count: u32, sym_rate: f64, timeout_s: f64, modcod: Modcod, pilots: bool, pls_data: u32, t: f64) -> PlsDetector {
        PlsDetector {
            count: count.max(1),
            dwell_s: Self::dwell_s(sym_rate),
            timeout_s,
            modcod,
            pilots,
            psk8: false,
            n0: (pls_data >> 16) as u16,
            last: 0xFFFF,
            n: 0,
            rep: 0,
            matched: false,
            t0: t,
            tc: t,
            configs: 1,
            by_decode: false,
        }
    }

    /// The configuration the detector wants in the core (the last
    /// [`PlsAction::Configure`]).
    pub fn modcod(&self) -> Modcod {
        self.modcod
    }

    pub fn pilots(&self) -> bool {
        self.pilots
    }

    /// The core receives 8PSK and short frames (VERSION >= [`VERSION_8PSK`]):
    /// their decodes reconfigure it too.
    pub fn with_8psk(mut self, psk8: bool) -> PlsDetector {
        self.psk8 = psk8;
        self
    }

    /// Another dwell (f64::INFINITY: never flip the pilots, for a caller
    /// that steps through the hypotheses itself).
    pub fn with_dwell_s(mut self, dwell_s: f64) -> PlsDetector {
        self.dwell_s = dwell_s;
        self
    }

    /// Configurations so far, the first one included.
    pub fn configurations(&self) -> u32 {
        self.configs
    }

    /// Equal decodes in a row of the detected code (after
    /// [`PlsAction::Detected`]), or of the configured one.
    pub fn run(&self) -> u32 {
        self.n
    }

    fn configure(&mut self, modcod: Modcod, pilots: bool, by_decode: bool) -> PlsAction {
        self.modcod = modcod;
        self.pilots = pilots;
        self.by_decode = by_decode;
        PlsAction::Configure { modcod, pilots }
    }

    /// The caller has loaded the last [`PlsAction::Configure`]; `pls_data`
    /// and `t` read after that. Some(Timeout) when the timeout has passed
    /// (checked after a configuration that a decode asked for, as detect()
    /// does).
    pub fn configured(&mut self, pls_data: u32, t: f64) -> Option<PlsAction> {
        self.n0 = (pls_data >> 16) as u16;
        self.n = 0;
        self.rep = 0;
        self.matched = false;
        self.last = 0xFFFF;
        self.tc = t;
        self.configs += 1;
        let by_decode = std::mem::take(&mut self.by_decode);
        (by_decode && t - self.t0 > self.timeout_s).then_some(PlsAction::Timeout)
    }

    /// A PLS_DATA reading at time `t` (every few ms).
    pub fn update(&mut self, pls_data: u32, t: f64) -> PlsStep {
        let mut step = PlsStep::default();
        let nd = (pls_data >> 16) as u16;
        if nd != self.n0 {
            self.n0 = nd;
            let c = pls_data & PLS_CODE_MASK;
            let (mc, pc, sh) = (c & 31, c & PLS_PILOTS != 0, c & PLS_SHORT != 0);
            self.rep = if c == self.last { self.rep + 1 } else { 1 };
            self.last = c;
            let cfg = mc == self.modcod.modcod() && pc == self.pilots && sh == self.modcod.short();
            self.n = if cfg { self.n + 1 } else { 0 };
            let d = PlsDecode::from_reg(c | PLS_VALID | PLS_CONF | (nd as u32) << 16);
            step.decode = Some((d, if cfg { self.n } else { self.rep }));
            if cfg {
                self.matched = true;
                self.tc = t;
                if self.n >= self.count {
                    step.action = Some(PlsAction::Detected(d));
                    return step;
                }
            } else if let Some(m) = Modcod::from_code(mc, sh).filter(|m| self.psk8 || m.basic()) {
                if !self.matched || self.rep >= 2 {
                    step.action = Some(self.configure(m, pc, true));
                    return step;
                }
            } else if mc < 29 && self.rep >= 2 * self.count {
                self.n = self.rep;
                step.action = Some(PlsAction::Detected(d));
                return step;
            }
        }
        if t - self.t0 > self.timeout_s {
            step.action = Some(PlsAction::Timeout);
        } else if t - self.tc > self.dwell_s {
            step.action = Some(self.configure(self.modcod, !self.pilots, false));
        }
        step
    }
}

/// Decoded status, the quantities of the dvbs2-rx status line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RxStatus {
    pub fs_state: &'static str,
    /// Carrier frequency offset, Hz.
    pub freq_hz: f64,
    /// Es/N0 estimate in dB (99 when the noise estimate is not positive).
    pub esn0_db: f64,
    /// AD-side digital AGC gain (linear).
    pub agc_gain: f64,
    pub ldpc_frames: u32,
    pub ldpc_failed: u32,
    pub bch_corrected: u32,
    pub bch_failed: u32,
    pub pkt_dropped: u32,
    pub fs_found: u32,
    pub fs_flywheel: u32,
    pub fs_lost: u32,
    pub carrier_acq: u32,
    pub false_lock: u32,
    pub carrier_retype: u32,
    /// IN_OVF + DDC_DROPPED.
    pub overflows: u32,
    /// The PLS decoder (cores >= [`VERSION_PLS`]).
    pub pls: Option<PlsStatus>,
    /// The LLR queue (core 2.0).
    pub llrq: Option<LlrqStatus>,
}

impl RxStatus {
    /// Decode the registers for a symbol rate.
    pub fn decode(r: &StatusRegs, sym_rate: f64) -> RxStatus {
        let amp = r.amp as f64;
        let en = r.energy as f64 * 16.0;
        let esn0_db = if en > amp * amp { 10.0 * (amp * amp / (en - amp * amp)).log10() } else { 99.0 };
        RxStatus {
            fs_state: FS_STATES[(r.fs_state & 3) as usize],
            freq_hz: r.freq as i32 as f64 / 4294967296.0 * sym_rate,
            esn0_db,
            agc_gain: r.agc_gain as f64 / 4096.0,
            ldpc_frames: r.ldpc_frames,
            ldpc_failed: r.ldpc_failed,
            bch_corrected: r.bch & 0xFFFF,
            bch_failed: r.bch >> 16,
            pkt_dropped: r.pkt_dropped,
            fs_found: r.fs_found,
            fs_flywheel: r.fs_flywheel,
            fs_lost: r.fs_lost,
            carrier_acq: r.carrier_acq & 0xFFFF,
            false_lock: r.carrier_acq >> 16,
            carrier_retype: r.carrier_retype,
            overflows: r.in_ovf.wrapping_add(r.ddc_dropped),
            pls: r.pls.as_ref().map(|p| PlsStatus::decode(p, sym_rate)),
            llrq: r.llrq.as_ref().map(LlrqStatus::decode),
        }
    }
}

/// The dvbs2-rx status line (without the leading `\r`), character for
/// character: `ber` from [`BerMeter::update`], `ts_packets`, `crc_errors`
/// and `bad` from the [`FrameTracker`]. With the PLS decoder it ends with
/// the last confident decode of a data header (`, PLS qpsk3/4 pilots`, `!`
/// when it is not the configured `modcod` (code and frame size) / `pilots`,
/// `, PLS -` before one),
/// with the LLR queue (core 2.0) then `, LLRQ frames/waiting(most)/dropped/AXI
/// errors`.
pub fn status_line(
    modcod: Modcod,
    pilots: bool,
    s: &RxStatus,
    ber: (f64, f64),
    ts_packets: u64,
    crc_errors: u64,
    bad: u64,
) -> String {
    use crate::cfmt::{e, f};
    let pls = match &s.pls {
        None => String::new(),
        Some(p) if p.data.valid => format!(
            ", PLS {}{}{}{}",
            p.data.name(),
            if p.data.pilots { " pilots" } else { "" },
            if p.data.short { " short" } else { "" },
            if p.data.differs(modcod, pilots) { "!" } else { "" }
        ),
        Some(_) => ", PLS -".to_string(),
    };
    let lq = match &s.llrq {
        None => String::new(),
        Some(q) => format!(", LLRQ {}/{}({})/{}/{}", q.frames, q.depth, q.depth_max, q.dropped, q.axi_errors),
    };
    format!(
        "{} {}, {} Hz, Es/N0 {} dB, BER {} (after LDPC {}), AGC {}, frames {} (LDPC failed {}, BCH corrected {} failed {}, dropped {}), \
         TS {} (CRC {}, bad {}), fs {}/{}/{}, acq {} fa {} retype {}, ovf {}{}{}   ",
        modcod,
        s.fs_state,
        f(s.freq_hz, 0, true),
        f(s.esn0_db, 1, false),
        e(ber.0, 2),
        e(ber.1, 1),
        f(s.agc_gain, 2, false),
        s.ldpc_frames,
        s.ldpc_failed,
        s.bch_corrected,
        s.bch_failed,
        s.pkt_dropped,
        ts_packets,
        crc_errors,
        bad,
        s.fs_found,
        s.fs_flywheel,
        s.fs_lost,
        s.carrier_acq,
        s.false_lock,
        s.carrier_retype,
        s.overflows,
        pls,
        lq
    )
}

/// Bit error rates between two readings of the wrapping counters
/// RAW_ERR / RAW_BITS / BCH_BITERR.
#[derive(Debug, Clone, Copy, Default)]
pub struct BerMeter {
    raw0: u32,
    bits0: u32,
    bch0: u32,
}

impl BerMeter {
    /// `(BER before LDPC, BER after LDPC)` since the previous call (NaN
    /// when no bits were counted). The first call measures since reset.
    pub fn update(&mut self, r: &StatusRegs) -> (f64, f64) {
        let nb = r.raw_bits.wrapping_sub(self.bits0) as f64;
        let pre = if nb > 0.0 { r.raw_err.wrapping_sub(self.raw0) as f64 / nb } else { f64::NAN };
        let post = if nb > 0.0 { r.bch_biterr.wrapping_sub(self.bch0) as f64 / nb } else { f64::NAN };
        self.raw0 = r.raw_err;
        self.bits0 = r.raw_bits;
        self.bch0 = r.bch_biterr;
        (pre, post)
    }
}

/// One SNAP_DATA word as a constellation point `(I, Q)`.
pub fn snap_point(v: u32) -> (i16, i16) {
    (v as u16 as i16, (v >> 16) as u16 as i16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pls_detector() {
        let w = |code: u32, n: u32| code | PLS_VALID | PLS_CONF | n << 16;
        let q = |s: &str| s.parse::<Modcod>().unwrap();
        let cfg = |m: &str, p: bool| Some(PlsAction::Configure { modcod: q(m), pilots: p });
        // 1 MS/s: dwell 0.5 s; started with qpsk1/2, no pilots
        let mut d = PlsDetector::new(3, 1e6, 30.0, q("qpsk1/2"), false, w(4, 5), 0.0);
        assert_eq!(d.update(w(4, 5), 0.01), PlsStep::default(), "old decode");
        // a decode of another QPSK code, the first since configured: configure
        let s = d.update(w(7 | PLS_PILOTS, 6), 0.02);
        assert_eq!(s.decode.unwrap().0.name(), "qpsk3/4");
        assert_eq!(s.decode.unwrap().1, 1);
        assert_eq!(s.action, cfg("qpsk3/4", true));
        assert_eq!((d.modcod(), d.pilots()), (q("qpsk3/4"), true));
        assert_eq!(d.configured(w(7 | PLS_PILOTS, 6), 0.03), None);
        assert_eq!(d.configurations(), 2);
        // two decodes of the configured code, then another one: no
        // reconfiguration on a single decode after a match
        assert_eq!(d.update(w(7 | PLS_PILOTS, 7), 0.10).decode.unwrap().1, 1);
        assert_eq!(d.update(w(7 | PLS_PILOTS, 8), 0.13).decode.unwrap().1, 2);
        let s = d.update(w(5, 9), 0.16);
        assert_eq!((s.decode.unwrap().1, s.action), (1, None));
        assert_eq!(d.run(), 0, "the configured code's run starts over");
        // the configured code again: 1, 2, 3 -> detected
        for (k, n) in [(10, 1), (11, 2)] {
            assert_eq!(d.update(w(7 | PLS_PILOTS, k), 0.2 + k as f64 * 0.03).action, None);
            assert_eq!(d.run(), n);
        }
        let s = d.update(w(7 | PLS_PILOTS, 12), 0.6);
        let Some(PlsAction::Detected(c)) = s.action else { panic!("{s:?}") };
        assert_eq!((c.name(), c.pilots, c.short, c.receivable(false)), ("qpsk3/4", true, false, Some(q("qpsk3/4"))));
        assert_eq!(d.run(), 3);

        // after a match, the same other code twice in a row: configure
        let mut d = PlsDetector::new(3, 1e6, 30.0, q("qpsk1/2"), true, w(0, 0), 0.0);
        assert_eq!(d.update(w(4 | PLS_PILOTS, 1), 0.1).action, None);
        assert_eq!(d.update(w(9, 2), 0.2).action, None);
        assert_eq!(d.update(w(9, 3), 0.3).action, cfg("qpsk5/6", false));
        assert_eq!(d.configured(w(9, 3), 0.3), None);
        // the dwell (0.5 s, from the configuration) without a decode of the
        // configured code: the other pilots; a decode of another code (not
        // QPSK) does not restart it
        assert_eq!(d.update(w(13, 4), 0.6).action, None);
        assert_eq!(d.update(w(9, 4), 0.8).action, None);
        assert_eq!(d.update(w(9, 4), 0.81).action, cfg("qpsk5/6", true));
        d.configured(w(9, 4), 0.81);
        // a decode of the configured code restarts the dwell
        assert_eq!(d.update(w(9 | PLS_PILOTS, 5), 1.2).action, None);
        assert_eq!(d.update(w(9 | PLS_PILOTS, 5), 1.7).action, None);
        assert_eq!(d.update(w(9 | PLS_PILOTS, 5), 1.71).action, cfg("qpsk5/6", false));
        d.configured(w(9 | PLS_PILOTS, 5), 1.71);

        // codes this receiver cannot demodulate: 2 x count equal decodes;
        // short QPSK frames are one of them; reserved codes never
        let mut d = PlsDetector::new(2, 1e6, 30.0, q("qpsk1/2"), false, w(0, 0xFFFE), 0.0);
        for k in 0..3u32 {
            assert_eq!(d.update(w(7 | PLS_SHORT, 0xFFFF_u32.wrapping_add(k) & 0xFFFF), 0.01 * k as f64).action, None, "{k}");
        }
        let Some(PlsAction::Detected(c)) = d.update(w(7 | PLS_SHORT, 2), 0.04).action else { panic!() };
        assert_eq!((c.name(), c.short, c.receivable(false), d.run()), ("qpsk3/4", true, None, 4));
        let mut d = PlsDetector::new(1, 1e6, 30.0, q("qpsk1/2"), false, w(0, 0), 0.0);
        assert_eq!(d.update(w(13, 1), 0.01).action, None);
        let Some(PlsAction::Detected(c)) = d.update(w(13, 2), 0.02).action else { panic!() };
        assert_eq!((c.name(), c.receivable(false), c.receivable(true)), ("8psk2/3", None, Some(q("8psk2/3"))));
        for k in 3..10 {
            assert_eq!(d.update(w(30, k), 0.01 * k as f64).action, None, "reserved30");
        }

        // a 2.1 core (with_8psk): 8PSK and short codes are hints too, the
        // configured code includes the frame size; 16APSK is reported
        let mut d = PlsDetector::new(2, 1e6, 30.0, q("qpsk1/2"), false, w(0, 0), 0.0).with_8psk(true);
        assert_eq!(d.update(w(13 | PLS_PILOTS, 1), 0.01).action, cfg("8psk2/3", true));
        d.configured(w(13 | PLS_PILOTS, 1), 0.02);
        assert_eq!(d.update(w(13 | PLS_PILOTS | PLS_SHORT, 2), 0.03).action, cfg("8psk2/3 short", true));
        d.configured(w(13 | PLS_PILOTS | PLS_SHORT, 2), 0.04);
        assert_eq!(d.update(w(13 | PLS_PILOTS | PLS_SHORT, 3), 0.05).action, None);
        let Some(PlsAction::Detected(c)) = d.update(w(13 | PLS_PILOTS | PLS_SHORT, 4), 0.06).action else { panic!() };
        assert_eq!((c.to_modcod(), c.differs(q("8psk2/3 short"), true), c.differs(q("8psk2/3"), true)), (Some(q("8psk2/3 short")), false, true));
        // short 9/10 does not exist: an unsupported code
        let mut d = PlsDetector::new(1, 1e6, 30.0, q("qpsk1/2"), false, w(0, 0), 0.0).with_8psk(true);
        assert_eq!(d.update(w(11 | PLS_SHORT, 1), 0.01).action, None);
        let Some(PlsAction::Detected(c)) = d.update(w(11 | PLS_SHORT, 2), 0.02).action else { panic!() };
        assert_eq!((c.name(), c.short, c.to_modcod()), ("qpsk9/10", true, None));
        let mut d = PlsDetector::new(1, 1e6, 30.0, q("qpsk1/2"), false, w(0, 0), 0.0).with_8psk(true);
        assert_eq!(d.update(w(19, 1), 0.01).action, None);
        assert!(matches!(d.update(w(19, 2), 0.02).action, Some(PlsAction::Detected(_))), "16apsk3/4");

        // the timeout; also right after a configuration a decode asked for
        let mut d = PlsDetector::new(3, 33e3, 2.0, q("qpsk1/2"), false, w(0, 0), 0.0);
        assert_eq!(PlsDetector::dwell_s(33e3), 10.0 * 33282.0 / 33e3);
        assert_eq!(d.update(w(0, 0), 2.0).action, None);
        assert_eq!(d.update(w(0, 0), 2.001).action, Some(PlsAction::Timeout));
        let mut d = PlsDetector::new(3, 33e3, 2.0, q("qpsk1/2"), false, w(0, 0), 0.0);
        assert_eq!(d.update(w(1, 1), 1.999).action, cfg("qpsk1/4", false));
        assert_eq!(d.configured(w(1, 1), 2.001), Some(PlsAction::Timeout));
        // ... but not after a pilots flip (detect() checks before it)
        let mut d = PlsDetector::new(3, 1e6, 0.6, q("qpsk1/2"), false, w(0, 0), 0.0);
        assert_eq!(d.update(w(0, 0), 0.55).action, cfg("qpsk1/2", true));
        assert_eq!(d.configured(w(0, 0), 0.65), None);
        assert_eq!(d.update(w(0, 0), 0.65).action, Some(PlsAction::Timeout));
    }

    #[test]
    fn slots_and_budget() {
        assert_eq!((core_slots(0x0001_0402), core_slots(VERSION_SLOTS), core_slots(0x0002_0105), core_slots(0x0003_0000)), (1, 2, 2, 0));
        let q = |s: &str| s.parse::<Modcod>().unwrap();
        // rx2_design.md 6.2 (normal frames with pilots)
        assert_eq!(iteration_budget(&[(q("qpsk1/4"), true, 2.38e6)]), 22);
        assert_eq!(iteration_budget(&[(q("qpsk1/4"), true, 2e6), (q("qpsk1/4"), true, 333e3)]), 22);
        assert_eq!(iteration_budget(&[(q("qpsk1/2"), true, 2e6), (q("qpsk1/2"), true, 333e3)]), 26);
        assert_eq!(iteration_budget(&[(q("qpsk4/5"), true, 1.5e6), (q("qpsk2/3"), true, 333e3)]), 46);
        assert_eq!(iteration_budget(&[(q("qpsk1/2"), true, 333e3), (q("qpsk1/2"), true, 333e3)]), 63);
        let c = llrq_cfg(&[(q("qpsk1/2"), true, 1e6), (q("qpsk3/4"), true, 1e6)]);
        assert_eq!((c & 0x1F, (c >> 8) & 0x3F, (c >> 16) & 0x3F), (16, 3, 35));
        // 8PSK: 1.5 x the frames per symbol; short frames: 4 x, a quarter of
        // the clocks per iteration and the Chien search a position a clock
        assert_eq!(iteration_budget(&[(q("8psk2/3"), true, 2e6)]), 25);
        assert_eq!(iteration_budget(&[(q("qpsk1/2 short"), true, 2e6)]), 27);
        assert_eq!(iteration_budget(&[(q("8psk8/9 short"), false, 2.27e6)]), 31);
        assert_eq!(ldpc_clk_it(q("8psk9/10")), 26640);
        assert_eq!(ldpc_clk_it(q("qpsk8/9 short")), 6800);
        assert!(core_receives(VERSION_SLOTS, q("qpsk9/10")) && !core_receives(VERSION_SLOTS, q("qpsk1/2 short")));
        assert!(core_receives(VERSION_8PSK, q("8psk3/5 short")));
    }

    #[test]
    fn model_constants() {
        assert_eq!(timing_gains(0.002), (TIMING_KP, TIMING_KI));
        assert_eq!(pll_gains(0.002), (PLL_KP, PLL_KI));
        assert_eq!(fs_threshold(0.2), FS_THRESH);
    }

    #[test]
    fn timing_integrator_start() {
        assert_eq!(timing_integ0(12e6 / 36.0, 333000.0), 33588);
        assert_eq!(timing_integ0(12e6 / 182.0, 66000.0), -33521);
        assert_eq!(timing_integ0(12e6 / 364.0, 33000.0), -33521);
        let s = RxParams { sym_rate: 12e6 / 36.0, requested_rate: Some(333000.0), ..Default::default() }.setup().unwrap();
        assert_eq!(s.timing_integ0, 33588);
        assert_eq!(RxParams { sym_rate: 333333.0, ..Default::default() }.setup().unwrap().timing_integ0, 0);
        assert!(!RxSetup::has_timing_integ(VERSION_CIC) && RxSetup::has_timing_integ(VERSION_TIMING_INTEG));
    }

    #[test]
    fn setup_defaults() {
        // the system's 12 MS/s: 500 kS/s is decimation 12, FIR alone
        let s = RxParams::default().setup().unwrap();
        assert_eq!((s.decim, s.cic_r, s.fir_d), (12, 1, 12));
        assert_eq!(s.fs, 12e6);
        assert_eq!(s.rf_bandwidth, None);
        assert_eq!(s.ddc_coefs.len(), 144);
        assert!((s.ddc_coefs.iter().sum::<i32>() - 65536).abs() <= 8);
        assert_eq!(s.modcod_reg, 4);
        assert_eq!(s.ddc_cfg, 12 | 144 << 8 | 12 << 24);
        assert_eq!(s.ddc_cic, 0);
        assert_eq!(s.rrc_words.len(), 1024);
        // -d alone: ADC 2 x sym_rate x decim, RF bandwidth narrowed
        let s = RxParams { decim: Some(3), ..Default::default() }.setup().unwrap();
        assert_eq!((s.fs, s.rf_bandwidth), (3e6, Some(810e3)));
        assert_eq!(RxParams { adc_rate: AdcRate::Auto, ..Default::default() }.setup().unwrap().decim, 3);
        assert_eq!(RxParams { decim: Some(1), ..Default::default() }.setup().unwrap().ddc_coefs, vec![65536, 0]);
        // 33.33 kS/s at 12 MS/s: 180 = CIC 6 x FIR 30
        let s = RxParams { sym_rate: 33333.0, ..Default::default() }.setup().unwrap();
        assert_eq!((s.decim, s.cic_r, s.fir_d, s.cic_shift), (180, 6, 30, 3));
        assert_eq!((s.fs, s.sym_rate, s.rf_bandwidth), (12e6, 12e6 / 360.0, None));
        assert_eq!(s.ddc_cic, 6 | 3 << 8);
        assert!(s.check_version(0x0001_0000).is_err() && s.check_version(VERSION_CIC).is_ok());
        for bad in [37u32, 1025, 1021] {
            assert!(RxParams { decim: Some(bad), ..Default::default() }.setup().is_err(), "{bad}");
        }
        assert!(RxParams { adc_rate: AdcRate::Hz(12e6), sym_rate: 333e3, ..Default::default() }.setup().is_err());
        assert!(RxParams { adc_rate: AdcRate::Hz(12e6), decim: Some(10), ..Default::default() }.setup().is_err());
    }

    #[test]
    fn split_rules() {
        assert_eq!(ddc_split(1), Some((1, 1)));
        assert_eq!(ddc_split(12), Some((1, 12)));
        assert_eq!(ddc_split(16), Some((2, 8)));
        assert_eq!(ddc_split(33), Some((3, 11)));
        assert_eq!(ddc_split(1024), Some((32, 32)));
        assert_eq!(ddc_split(37), None);
        assert_eq!(ddc_split(0), None);
        assert_eq!(cic_shift_for(2), 0);
        assert_eq!(cic_shift_for(4), 1);
        assert_eq!(cic_shift_for(32), 10);
    }

    #[test]
    fn tracker() {
        let m = Modcod::DEFAULT;
        let mut fr = crate::bbframe::BbFramer::new(m, 0.35);
        let ts: Vec<u8> = (0..400).flat_map(|k| {
            let mut p = [k as u8; TS_LEN];
            p[0] = 0x47;
            p
        }).collect();
        let frames = fr.frame_all(&ts);
        let mut t = FrameTracker::new();
        let mut out = 0;
        let hdr = |len: usize, cnt: u64, mc: u32| len as u64 | cnt << 16 | (mc as u64) << 32 | 3 << 48 | 1 << 55 | 0xB5 << 56;
        for (k, f) in frames.chunks_exact(m.kbch_bytes()).enumerate() {
            let cnt = if k >= 3 { k + 2 } else { k } as u64; // two frames lost after the 3rd
            let h = hdr(m.kbch_bytes(), cnt, m.modcod());
            assert_eq!(PacketHeader::from_u64(h).slot, 1);
            assert_eq!(PacketHeader::from_u64(h).code(), Some(m));
            let mut pkt = h.to_le_bytes().to_vec();
            pkt.extend_from_slice(f);
            t.packet(&pkt, |_| out += 1);
        }
        assert_eq!(t.lost, 2);
        assert_eq!(t.bad, 0);
        assert_eq!(t.ts_packets, out);
        assert_eq!(t.deframer.stats.crc_errors, 0); // the CRC chain restarts after the gap
        assert_eq!(t.deframer.stats.resyncs, 1);
        // the length must be the header's own MODCOD's Kbch
        let other = Modcod::from_modcod(m.modcod() + 1).unwrap();
        let mut pkt = hdr(m.kbch_bytes(), 0, other.modcod()).to_le_bytes().to_vec();
        pkt.resize(8 + 8192, 0);
        assert_eq!(t.packet(&pkt, |_| ()), PacketResult::BadPacket);
        pkt[..8].copy_from_slice(&hdr(m.kbch_bytes(), 0, 0).to_le_bytes());
        assert_eq!(t.packet(&pkt, |_| ()), PacketResult::BadPacket);
        assert_eq!(t.bad, 2);
        // short frames (header bit 38): the short Kbch; no short 9/10
        let sh = m.with_short(true).unwrap();
        let h = PacketHeader::from_u64(hdr(sh.kbch_bytes(), 0, sh.modcod()) | 1 << 38);
        assert_eq!((h.short, h.code(), h.copy_bytes()), (true, Some(sh), 888));
        pkt[..8].copy_from_slice(&(hdr(m.kbch_bytes(), 0, m.modcod()) | 1 << 38).to_le_bytes());
        assert_eq!(t.packet(&pkt, |_| ()), PacketResult::BadPacket);
        pkt[..8].copy_from_slice(&(hdr(58192 / 8, 0, 11) | 1 << 38).to_le_bytes());
        assert_eq!(t.packet(&pkt, |_| ()), PacketResult::BadPacket);
        assert_eq!(t.bad, 4);
    }

    #[test]
    fn status() {
        let r = StatusRegs { amp: 1000, energy: 62500 * 2, freq: (-(1i32 << 24)) as u32, bch: 3 | 2 << 16, ..Default::default() };
        let s = RxStatus::decode(&r, 1e6);
        assert!((s.esn0_db - 10.0 * (1e6f64 / 1e6).log10()).abs() < 1e-9);
        assert_eq!(s.bch_failed, 2);
        assert!((s.freq_hz + 1e6 / 256.0).abs() < 1e-9);
        assert_eq!(snap_point(0xFFFF_0001), (1, -1));
    }
}
