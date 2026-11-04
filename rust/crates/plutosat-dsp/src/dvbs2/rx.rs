//! DVB-S2 RX core set-up and data/status handling, port of the
//! computations in `dvbs2/sw/dvbs2_rx.c` (and the constants of
//! `dvbs2/model/rxfixed.py` it hard-codes).
//!
//! What the tool loads into the core (`dvbs2/rtl/dvbs2_rx_axi.sv`), see
//! [`RxSetup`]:
//!
//! | register | value |
//! |---|---|
//! | MODCOD | `modcod | pilots << 8` |
//! | GOLD_XA / GOLD_XB | Gold code x states |
//! | DDC_FINC | `llround(-offset / fs * 2^32)` |
//! | DDC_CFG | `dec | ntaps << 8 | (16 - ddc_gain) << 24` |
//! | DDC_CADDR = 0, DDC_CDATA x ntaps | DDC lowpass, 18-bit words |
//! | RRC_CADDR = 0, RRC_CDATA x 32*32 | RRC bank, 32 phases x 32 slots (25 used) |
//! | TIMING_GAINS | `kp | ki << 16` |
//! | FS_THRESH, PLL_KP, PLL_KI, LDPC_MAX_IT | constants / iterations |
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
pub const PLL_KP: u32 = 113624;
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
    ((2.1e6 / (2.0 * sym_rate)).ceil() as i64).max(1) as u32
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

/// PLL `(kp, ki)` words (`rxfixed.pll_gains`); 0.002 gives [`PLL_KP`],
/// [`PLL_KI`].
pub fn pll_gains(bw: f64) -> (u32, u32) {
    let (kp, ki) = loop_gains(bw, 1.0 / 2f64.sqrt());
    let unit = (P_TARGET as f64).sqrt() * 2f64.sqrt();
    let sc = 2f64.powi(32) / (2.0 * PI * unit);
    (py_round(kp * sc * 2f64.powi(8)), py_round(ki * sc * 2f64.powi(16)))
}

/// Frame sync threshold for a fraction of the noiseless peak
/// (`rxfixed.fs_threshold`); 0.2 gives [`FS_THRESH`].
pub fn fs_threshold(frac: f64) -> u32 {
    let a = frac * 89.0 * (P_TARGET >> 16) as f64;
    ((a * a) as i64 >> 8) as u32
}

/// Parameters of a reception (the options of dvbs2-rx).
#[derive(Debug, Clone, PartialEq)]
pub struct RxParams {
    pub sym_rate: f64,
    /// ADC samples per 2 symbols, 1..=32; `None`: [`default_decimation`].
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
}

impl Default for RxParams {
    fn default() -> Self {
        RxParams {
            sym_rate: 500e3,
            decim: None,
            modcod: Modcod::DEFAULT,
            pilots: false,
            rolloff: 0.35,
            gold: 0,
            offset_hz: 0.0,
            ddc_gain: 4,
            iterations: 30,
        }
    }
}

/// Everything dvbs2-rx writes to the core and the AD9363.
#[derive(Debug, Clone, PartialEq)]
pub struct RxSetup {
    pub decim: u32,
    /// ADC sample rate `2 * sym_rate * decim` (in_voltage_sampling_frequency).
    pub fs: f64,
    /// AD9363 RF bandwidth `max(sym_rate * (1 + rolloff) * 1.2, 200e3)`.
    pub rf_bandwidth: f64,
    pub modcod_reg: u32,
    pub gold_xa: u32,
    pub gold_xb: u32,
    pub ddc_finc: u32,
    pub ddc_cfg: u32,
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
}

impl RxParams {
    /// Compute the register values (same checks as dvbs2-rx).
    pub fn setup(&self) -> Result<RxSetup, ConfigError> {
        let dec = self.decim.unwrap_or_else(|| default_decimation(self.sym_rate));
        let fs = 2.0 * self.sym_rate * dec as f64;
        if !(1..=32).contains(&dec)
            || fs > FS_MAX
            || self.ddc_gain > 8
            || !(1..=63).contains(&self.iterations)
            || self.gold >= GOLD_CODES
        {
            return Err(ConfigError(format!("bad parameters (decimation {dec}, ADC rate {fs:.0})")));
        }
        let ddc = ddc_coefs(dec as usize);
        let bank = rrc_bank(self.rolloff);
        let (xa, xb) = gold_init(self.gold);
        Ok(RxSetup {
            decim: dec,
            fs,
            rf_bandwidth: (self.sym_rate * (1.0 + self.rolloff) * 1.2).max(200e3),
            modcod_reg: self.modcod.modcod() | (self.pilots as u32) << 8,
            gold_xa: xa,
            gold_xb: xb,
            ddc_finc: llround_u32(-self.offset_hz / fs * 4294967296.0),
            ddc_cfg: dec | (ddc.len() as u32) << 8 | (16 - self.ddc_gain) << 24,
            ddc_words: ddc.iter().map(|&c| c as u32 & 0x3FFFF).collect(),
            ddc_coefs: ddc,
            rrc_words: bank.iter().flatten().map(|&c| c as u32 & 0x3FFFF).collect(),
            rrc_bank: bank,
            timing_gains: TIMING_KP | TIMING_KI << 16,
            fs_thresh: FS_THRESH,
            pll_kp: PLL_KP,
            pll_ki: PLL_KI,
            ldpc_max_it: self.iterations,
        })
    }
}

impl RxSetup {
    /// The text `dvbs2-rx --dump-coefs` prints (32 RRC lines, the DDC
    /// line, the Gold states).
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
        s
    }
}

// ------------------------------------------------------------------ DMA

/// First 64-bit word of an RX DMA packet (little endian in memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    /// BBFRAME length in bytes (bits 15:0).
    pub len: u16,
    /// Frame counter (bits 31:16).
    pub count: u16,
    /// LDPC converged (bit 48).
    pub ldpc_ok: bool,
    /// BCH codeword valid (bit 49); the tool forwards frames with this set.
    pub bch_ok: bool,
    /// Magic, 0xB5 in a valid packet (bits 63:56).
    pub magic: u8,
}

impl PacketHeader {
    pub fn from_u64(h: u64) -> PacketHeader {
        PacketHeader {
            len: h as u16,
            count: (h >> 16) as u16,
            ldpc_ok: (h >> 48) & 1 != 0,
            bch_ok: (h >> 49) & 1 != 0,
            magic: (h >> 56) as u8,
        }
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

/// The main loop of dvbs2-rx on DMA packets: header checks, frame counter
/// gaps, BBFRAME de-adaptation. Statistics as the tool prints them.
#[derive(Clone)]
pub struct FrameTracker {
    kbch_bytes: usize,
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
    pub fn new(modcod: Modcod) -> FrameTracker {
        FrameTracker {
            kbch_bytes: modcod.kbch_bytes(),
            deframer: BbDeframer::new(),
            have_cnt: false,
            next_cnt: 0,
            bad: 0,
            lost: 0,
            ts_packets: 0,
        }
    }

    /// Process one DMA packet (at least [`PacketHeader::copy_bytes`] long).
    pub fn packet<S: FnMut(&[u8; TS_LEN])>(&mut self, pkt: &[u8], mut sink: S) -> PacketResult {
        let h = PacketHeader::parse(pkt);
        if h.magic != 0xB5 || h.len as usize != self.kbch_bytes {
            self.bad += 1;
            self.deframer.gap();
            return PacketResult::BadPacket;
        }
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
        let r = self.deframer.frame(&pkt[8..8 + self.kbch_bytes], |p| {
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
        }
    }
}

/// The dvbs2-rx status line (without the leading `\r`), character for
/// character: `ber` from [`BerMeter::update`], `ts_packets`, `crc_errors`
/// and `bad` from the [`FrameTracker`].
pub fn status_line(
    modcod: Modcod,
    s: &RxStatus,
    ber: (f64, f64),
    ts_packets: u64,
    crc_errors: u64,
    bad: u64,
) -> String {
    use crate::cfmt::{e, f};
    format!(
        "{} {}, {} Hz, Es/N0 {} dB, BER {} (after LDPC {}), AGC {}, frames {} (LDPC failed {}, BCH corrected {} failed {}, dropped {}), \
         TS {} (CRC {}, bad {}), fs {}/{}/{}, acq {} fa {} retype {}, ovf {}   ",
        modcod.name(),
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
        s.overflows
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
    fn model_constants() {
        assert_eq!(timing_gains(0.002), (TIMING_KP, TIMING_KI));
        assert_eq!(pll_gains(0.002), (PLL_KP, PLL_KI));
        assert_eq!(fs_threshold(0.2), FS_THRESH);
    }

    #[test]
    fn setup_defaults() {
        let s = RxParams::default().setup().unwrap();
        assert_eq!(s.decim, 3);
        assert_eq!(s.fs, 3e6);
        assert_eq!(s.ddc_coefs.len(), 36);
        assert!((s.ddc_coefs.iter().sum::<i32>() - 65536).abs() <= 8);
        assert_eq!(s.modcod_reg, 4);
        assert_eq!(s.ddc_cfg, 3 | 36 << 8 | 12 << 24);
        assert_eq!(s.rrc_words.len(), 1024);
        assert_eq!(RxParams { decim: Some(1), ..Default::default() }.setup().unwrap().ddc_coefs, vec![65536, 0]);
        assert!(RxParams { decim: Some(33), ..Default::default() }.setup().is_err());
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
        let mut t = FrameTracker::new(m);
        let mut out = 0;
        for (k, f) in frames.chunks_exact(m.kbch_bytes()).enumerate() {
            let cnt = if k >= 3 { k + 2 } else { k } as u64; // two frames lost after the 3rd
            let h: u64 = m.kbch_bytes() as u64 | cnt << 16 | 3 << 48 | 0xB5 << 56;
            let mut pkt = h.to_le_bytes().to_vec();
            pkt.extend_from_slice(f);
            t.packet(&pkt, |_| out += 1);
        }
        assert_eq!(t.lost, 2);
        assert_eq!(t.bad, 0);
        assert_eq!(t.ts_packets, out);
        assert_eq!(t.deframer.stats.crc_errors, 0); // the CRC chain restarts after the gap
        assert_eq!(t.deframer.stats.resyncs, 1);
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
