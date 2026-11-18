//! Spectrum: the [`SpectrumSource`] trait, the PL FFT driver ([`PlFft`],
//! `fft/` in PlutoSAT, `regs/fft.toml`), a simulated source and the thread
//! that time-shares the one FFT between the spectrum streams
//! ([`crate::fftsched`]): `spectrum` (the wideband rx0 view), `nb.spectrum`
//! (the narrowband overview, nbiq channel 4) and `nb.zoom` (a user's 48 kHz
//! channel), each only while someone watches; the FFT core is left idle
//! otherwise.

use crate::fftsched::{Demand, Pick, Scheduler, SrcKey};
use crate::hub::{Hub, SpecOpts, Stream};
use crate::nb::fake::FakeNbiq;
use crate::nb::NbShared;
use crate::proto;
use crate::util::{round, unix_us};
use axum::extract::ws::Message;
use plutosat_hw::{AxiDmac, CoreDev, DmaBuf, RegIo, RegIoExt, RxRing, UioMap};
use plutosat_regs::fft as reg;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Power of the bins.
#[derive(Debug, Clone, PartialEq)]
pub enum Power {
    /// dB (dBFS for the ADC sources).
    Db(Vec<f32>),
    /// Linear power (same reference: 1.0 = 0 dBFS).
    Linear(Vec<f32>),
}

impl Power {
    pub fn len(&self) -> usize {
        match self {
            Power::Db(v) | Power::Linear(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn into_db(self) -> Vec<f32> {
        match self {
            Power::Db(v) => v,
            Power::Linear(v) => v.into_iter().map(|p| 10.0 * p.max(1e-20).log10()).collect(),
        }
    }
}

/// One spectrum: N bins, lowest frequency first.
#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumFrame {
    /// 0 = rx0, 1 = rx1, 0x10 + c = nbiq channel c.
    pub source_id: u8,
    pub centre_hz: f64,
    pub bin_hz: f64,
    pub navg: u16,
    /// proto spectrum flags: bit 0 simulated, bit 1 FFT overflow, bit 2 saturated.
    pub flags: u8,
    pub power: Power,
}

/// The FFT's input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// AD9363 channel 0 / 1 at the ADC rate.
    Rx(u8),
    /// nbiq channel c (its tap).
    Nbiq(u8),
}

impl Input {
    /// Spectrum source id of the binary header.
    pub fn source_id(&self) -> u8 {
        match self {
            Input::Rx(n) => *n,
            Input::Nbiq(c) => 0x10 + c,
        }
    }
}

/// One average to compute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Job {
    pub input: Input,
    /// Sample rate of the input.
    pub fs: f64,
    /// Frequency of its DC bin.
    pub centre_hz: f64,
    pub navg: u32,
    /// Transform length (512..4096; the source may only do 4096, see
    /// [`SpectrumSource::lengths`]).
    pub n: u32,
}

/// A source of spectra (the PL FFT, a simulation).
pub trait SpectrumSource: Send {
    /// "pl" or "sim".
    fn kind(&self) -> &'static str;
    /// Compute one average (blocks for about navg FFT frames).
    fn frame(&mut self, job: &Job) -> Result<SpectrumFrame, String>;
    /// Stop (nobody watches).
    fn idle(&mut self);
    /// Time the last result readout took (PL FFT), s.
    fn readout_s(&self) -> Option<f64> {
        None
    }
    /// How the PL FFT's results are read.
    fn readout(&self) -> Option<ReadoutKind> {
        None
    }
    /// Transform lengths it computes.
    fn lengths(&self) -> &'static [u32] {
        ALL_LENS
    }
}

/// The transform lengths of an FFT core >= 1.1.
pub const ALL_LENS: &[u32] = &[512, 1024, 2048, 4096];
/// A 1.0 core: 4096 only.
pub const LENS_1_0: &[u32] = &[4096];

// ------------------------------------------------------------------ PL FFT

/// Sum of the reset window (4-term Blackman-Harris) / 2^17 (fft/README).
pub const WINDOW_SUM: f64 = 1469.1;
/// Full-scale amplitude of the 12-bit ADC sources.
pub const A_FS_ADC: f64 = 2048.0;

/// How the results get to the ARM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadoutKind {
    /// N single-word reads of the RESULT window after DONE (~1 ms for 4096).
    AxiLite,
    /// The result stream (core >= 1.1): axi_fft_dma writes each result as
    /// one packet into the `ring` map ([`DmaReadout`]).
    Dma,
}

/// Transform length N = 4096 >> CTRL.LEN (core >= 1.1; 1.0: 4096 only).
pub fn len_field(n: u32) -> Option<u32> {
    match n {
        4096 => Some(reg::ctrl::len::N4096),
        2048 => Some(reg::ctrl::len::N2048),
        1024 => Some(reg::ctrl::len::N1024),
        512 => Some(reg::ctrl::len::N512),
        _ => None,
    }
}

/// The result stream reader: an [`RxRing`] of [`reg::PKT_BYTES_MAX`]-byte
/// slots in the `ring` map; axi_dmac holds two transfers (one active, one
/// queued), both kept queued. A packet shorter than its slot (N < 4096)
/// ends its transfer at TLAST.
pub struct DmaReadout<D: RegIo, B: RegIo> {
    ring: RxRing<D, B>,
    /// The ring runs (reset and queued again after an idle period or an error).
    started: bool,
    beats: Vec<u64>,
    /// Packets dropped: older than the average asked for / not a packet.
    pub stale: u64,
    pub bad: u64,
}

/// Slots of the result ring (the board's ring map has room for 63).
pub const DMA_SLOTS: usize = 8;

impl<D: RegIo, B: RegIo> DmaReadout<D, B> {
    pub fn new(dmac: D, ring: B, ring_phys: u64) -> Result<Self, String> {
        let dmac = AxiDmac::probe(dmac).map_err(|e| format!("FFT DMA: {e}"))?;
        let slot = reg::PKT_BYTES_MAX as usize;
        let slots = (ring.size() / slot).min(DMA_SLOTS);
        let ring = RxRing::new(dmac, DmaBuf::new(ring, ring_phys), slot, slots).map_err(|e| format!("FFT DMA: {e}"))?;
        Ok(DmaReadout { ring, started: false, beats: vec![0; 2 + reg::N as usize / 2], stale: 0, bad: 0 })
    }

    /// Transfers in the controller's queue.
    pub fn queued(&self) -> usize {
        self.ring.queued()
    }
}

/// Driver of the PL spectrum analyser on any register regions: core
/// registers `R`, and for the result stream the axi_dmac `D` and the ring
/// `B`.
pub struct PlFft<R: RegIo, D: RegIo = R, B: RegIo = R> {
    regs: R,
    _uio: Option<plutosat_hw::Uio>,
    version: u32,
    /// What the core is set to (input, NAVG, N).
    cur: Option<(Input, u32, u32)>,
    dma: Option<DmaReadout<D, B>>,
    words: Vec<u32>,
    /// Time of the last result readout, s (statistics).
    pub readout_s: f64,
}

pub type BoardFft = PlFft<UioMap, UioMap, UioMap>;

/// First core version with the run-time length and the result stream.
pub const VERSION_STREAM: u32 = 0x0001_0100;

impl BoardFft {
    /// Open and lock the `fft` UIO device (absent in bitstreams without
    /// it); with `dma` the result stream when the core and the device tree
    /// have it (else the AXI-Lite readout).
    pub fn open(dma: bool) -> Result<BoardFft, String> {
        let dev = CoreDev::open(&reg::CORE).map_err(|e| e.to_string())?;
        let parts = if dma {
            match (dev.map("dmac"), dev.map("ring")) {
                (Ok(d), Ok(b)) => {
                    let phys = b.phys();
                    Some((d, b, phys))
                }
                (d, b) => {
                    let e = d.err().or(b.err()).map(|e| e.to_string()).unwrap_or_default();
                    tracing::warn!("FFT result DMA not available ({e}): AXI-Lite readout");
                    None
                }
            }
        } else {
            None
        };
        let CoreDev { uio, regs, .. } = dev;
        PlFft::with_dma(regs, parts, Some(uio))
    }
}

/// Spectra per second at an input rate (fft/README "Performance").
pub fn fft_frame_s(fs: f64, n: u32) -> f64 {
    crate::fftsched::fft_frame_s(fs, n)
}

/// Full-scale amplitude of the nbiq channels at their default gain 8.
pub const A_FS_NBIQ: f64 = 16384.0;

/// dB of a result word: `10 log10(w * k)` with `k` from [`db_scale`];
/// `a_fs`: the input's full-scale amplitude ([`A_FS_ADC`] for rx0 / rx1,
/// [`A_FS_NBIQ`] for the nbiq channels), so 0 dB is a full-scale ADC tone
/// for every source and N (the window sum scales with N, the default
/// schedules shift log2 N - 5 bits less: the two cancel).
pub fn db_scale(rshift: u32, navg: u32, scale: u32, a_fs: f64, n: u32) -> f32 {
    let log2n = n.max(512).trailing_zeros();
    let shift: u32 = (0..log2n).map(|s| (scale >> (2 * s)) & 3).sum();
    let r = a_fs * WINDOW_SUM * n as f64 / 4096.0 / 2f64.powi(shift as i32);
    (2f64.powi(rshift as i32) / navg.max(1) as f64 / (r * r)) as f32
}

/// `10 log10(x)` for x >= 1, within 0.0002 dB: the float's exponent plus a
/// 5th-order polynomial of its mantissa for log2 (exact at powers of 2).
/// Four times faster than `log10` on the A9 (4096 bins: ~0.8 ms there, a
/// third of the spectrum thread's CPU before).
#[inline]
pub fn db10_u32(x: u32) -> f32 {
    const C: [f32; 5] = [1.441_704, -0.708_054_3, 0.414_745_2, -0.194_754_29, 0.046_409_44];
    let b = (x as f32).to_bits();
    let e = ((b >> 23) as i32 - 127) as f32;
    let t = f32::from_bits((b & 0x007F_FFFF) | 0x3F80_0000) - 1.0;
    let p = ((((C[4] * t + C[3]) * t + C[2]) * t + C[1]) * t + C[0]) * t;
    10.0 * std::f32::consts::LOG10_2 * (e + p)
}

/// dB of the result words: `10 log10(x k)` (0: -200 dB).
fn to_db(w: impl Iterator<Item = u32>, k: f32, out: &mut Vec<f32>) {
    let kdb = 10.0 * k.log10();
    out.clear();
    out.extend(w.map(|x| if x == 0 { -200.0 } else { db10_u32(x) + kdb }));
}

impl<R: RegIo> PlFft<R, R, R> {
    /// AXI-Lite readout only.
    pub fn new(regs: R, uio: Option<plutosat_hw::Uio>) -> Result<Self, String> {
        PlFft::with_dma(regs, None, uio)
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> PlFft<R, D, B> {
    /// With `dma` (axi_dmac, ring, its physical address): the result stream
    /// on a core >= 1.1 that has it (INFO.STREAM), else AXI-Lite.
    pub fn with_dma(regs: R, dma: Option<(D, B, u64)>, uio: Option<plutosat_hw::Uio>) -> Result<Self, String> {
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("fft core not found (ID {id:08x})"));
        }
        let version = regs.read32(reg::CORE.version_offset);
        let stream = version >= VERSION_STREAM && reg::info::STREAM.get(regs.read32(reg::INFO.offset)) != 0;
        let dma = match dma {
            Some((d, b, phys)) if stream => match DmaReadout::new(d, b, phys) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!("{e}: AXI-Lite readout");
                    None
                }
            },
            Some(_) => {
                tracing::warn!("FFT core {version:08x} has no result stream: AXI-Lite readout");
                None
            }
            None => None,
        };
        Ok(PlFft { regs, _uio: uio, version, cur: None, dma, words: vec![0; reg::N as usize], readout_s: 0.0 })
    }

    pub fn readout(&self) -> ReadoutKind {
        if self.dma.is_some() {
            ReadoutKind::Dma
        } else {
            ReadoutKind::AxiLite
        }
    }

    /// The core takes CTRL.LEN (N < 4096).
    pub fn run_time_len(&self) -> bool {
        self.version >= VERSION_STREAM
    }

    /// The DMA path's statistics (stale, bad packets), if it is used.
    pub fn dma_stats(&self) -> Option<(u64, u64, usize)> {
        self.dma.as_ref().map(|d| (d.stale, d.bad, d.queued()))
    }

    /// Set the input, NAVG and N; a source switch aborts whatever runs
    /// (fft/README: CTRL, then CMD.ABORT). With the stream CTRL.STREAM is
    /// set (single averages: START per result, RUN = 0).
    fn configure(&mut self, input: Input, navg: u32, n: u32) {
        if self.cur == Some((input, navg, n)) {
            return;
        }
        let d = &self.regs;
        let (src, scale) = match input {
            Input::Rx(k) => (reg::ctrl::SRC.val(k as u32), reg::SCALE_RX),
            Input::Nbiq(c) => (reg::ctrl::SRC.val(reg::ctrl::src::NBIQ) | reg::ctrl::NB_CH.val(c as u32), reg::SCALE_NBIQ),
        };
        let len = if self.run_time_len() { reg::ctrl::LEN.val(len_field(n).unwrap_or(0)) } else { 0 };
        let stream = if self.dma.is_some() { reg::ctrl::STREAM.val(1) } else { 0 };
        let rshift = (31 - navg.max(1).leading_zeros()).min(reg::RSHIFT_MAX);
        d.wr(reg::CTRL, src | len | stream);
        if self.cur.map(|c| c.0) != Some(input) {
            d.wr(reg::CMD, reg::cmd::ABORT.val(1));
        }
        d.wr(reg::NAVG, navg);
        d.wr(reg::SCALE, scale);
        d.wr(reg::RSHIFT, rshift);
        d.wr(reg::FLAGS, 0x1F);
        self.cur = Some((input, navg, n));
    }

    fn want_src(input: Input) -> (u32, u32) {
        match input {
            Input::Rx(k) => (k as u32, 0),
            Input::Nbiq(c) => (reg::ctrl::src::NBIQ, c as u32),
        }
    }

    /// One average over AXI-Lite: START, wait for DONE, read RES_CFG and
    /// the N RESULT words.
    fn frame_lite(&mut self, job: &Job, navg: u32, n: u32) -> Result<(u32, u32, u32, Vec<f32>), String> {
        let avg_s = navg as f64 * fft_frame_s(job.fs, n);
        let d = &self.regs;
        d.wr(reg::CMD, reg::cmd::START.val(1));
        std::thread::sleep(Duration::from_secs_f64(avg_s));
        let deadline = Instant::now() + Duration::from_secs_f64(1.0 + 2.0 * avg_s);
        while d.rd(reg::DONE) & 1 == 0 {
            if Instant::now() > deadline {
                // a stuck average: start clean next time
                self.cur = None;
                return Err("FFT: no result (timeout)".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let cfg = d.rd(reg::RES_CFG);
        let scale = d.rd(reg::RES_SCALE);
        let flags = d.rd(reg::FLAGS);
        if flags != 0 {
            d.wr(reg::FLAGS, flags);
        }
        if reg::res_cfg::SRC.get(cfg) != Self::want_src(job.input).0 {
            return Err(format!("FFT: result of source {} (wanted {})", reg::res_cfg::SRC.get(cfg), Self::want_src(job.input).0));
        }
        // (core 1.0: no LOG2N field, 4096 words)
        let log2n = reg::res_cfg::LOG2N.get(cfg);
        let rn = if self.run_time_len() && (reg::LOG2N_MIN..=12).contains(&log2n) { 1 << log2n } else { reg::N };
        let t_read = Instant::now();
        let mut w = std::mem::take(&mut self.words);
        for (j, x) in w[..rn as usize].iter_mut().enumerate() {
            *x = d.read32(reg::RESULT.offset + 4 * j);
        }
        self.readout_s = t_read.elapsed().as_secs_f64();
        let a_fs = if matches!(job.input, Input::Nbiq(_)) { A_FS_NBIQ } else { A_FS_ADC };
        let k = db_scale(reg::res_cfg::RSHIFT.get(cfg), reg::res_cfg::NAVG.get(cfg), scale, a_fs, rn);
        let mut db = Vec::with_capacity(rn as usize);
        to_db(w[..rn as usize].iter().copied(), k, &mut db);
        self.words = w;
        let fl = ((reg::flags::FFT_OVF.get(flags) != 0) as u32 * 2) | ((reg::flags::SAT.get(flags) != 0) as u32 * 4);
        Ok((reg::res_cfg::NAVG.get(cfg), fl, rn, db))
    }

    /// One average through the result stream: START (the SEQ of the new
    /// result is above AVGS now), wait for its packet in the ring, check the
    /// header, convert the words.
    fn frame_dma(&mut self, job: &Job, navg: u32, n: u32) -> Result<(u32, u32, u32, Vec<f32>), String> {
        let avg_s = navg as f64 * fft_frame_s(job.fs, n);
        let d = &self.regs;
        let dma = self.dma.as_mut().unwrap();
        if !dma.started {
            // nothing may wait for or be in the stream from before (the DMA is stopped)
            d.wr(reg::CMD, reg::cmd::STR_ABORT.val(1));
            dma.ring.start().map_err(|e| format!("FFT DMA: {e}"))?;
            dma.started = true;
        } else {
            dma.ring.fill().map_err(|e| format!("FFT DMA: {e}"))?;
        }
        let seq0 = d.rd(reg::AVGS);
        d.wr(reg::CMD, reg::cmd::START.val(1));
        std::thread::sleep(Duration::from_secs_f64(avg_s));
        let deadline = Instant::now() + Duration::from_secs_f64(1.0 + 2.0 * avg_s);
        let (want_src, want_ch) = Self::want_src(job.input);
        loop {
            let Some(off) = dma.ring.poll() else {
                if Instant::now() > deadline {
                    self.cur = None;
                    dma.started = false;
                    return Err(format!("FFT: no result packet (timeout, STR_SENT {})", d.rd(reg::STR_SENT)));
                }
                std::thread::sleep(Duration::from_micros(150));
                continue;
            };
            let t_read = Instant::now();
            let buf = &dma.ring.buf;
            let h0 = buf.read_u64(off);
            let h1 = buf.read_u64(off + 8);
            use reg::pkt::{hdr0, hdr1};
            let log2n = hdr0::LOG2N.get(h0) as u32;
            let seq = hdr0::SEQ.get(h0) as u32;
            if hdr0::MAGIC.get(h0) as u32 != reg::PKT_MAGIC || !(reg::LOG2N_MIN..=12).contains(&log2n) {
                dma.bad += 1;
                dma.ring.release().map_err(|e| e.to_string())?;
                continue;
            }
            // an older result (an average whose packet came late) or one of
            // another configuration: not this one
            let rn = 1u32 << log2n;
            if (seq.wrapping_sub(seq0) as i32) <= 0
                || hdr0::SRC.get(h0) as u32 != want_src
                || (want_src == reg::ctrl::src::NBIQ && hdr0::NB_CH.get(h0) as u32 != want_ch)
                || rn != n
            {
                dma.stale += 1;
                dma.ring.release().map_err(|e| e.to_string())?;
                continue;
            }
            let beats = &mut dma.beats[..rn as usize / 2];
            buf.copy_out_u64(off + 16, beats);
            self.readout_s = t_read.elapsed().as_secs_f64();
            dma.ring.release().map_err(|e| e.to_string())?;
            let a_fs = if matches!(job.input, Input::Nbiq(_)) { A_FS_NBIQ } else { A_FS_ADC };
            let pnavg = hdr1::NAVG.get(h1) as u32;
            let k = db_scale(hdr0::RSHIFT.get(h0) as u32, pnavg, hdr1::SCALE.get(h1) as u32, a_fs, rn);
            let mut db = Vec::with_capacity(rn as usize);
            to_db(beats.iter().flat_map(|&b| [b as u32, (b >> 32) as u32]), k, &mut db);
            let fl = ((hdr0::FFT_OVF.get(h0) != 0) as u32 * 2) | ((hdr0::SAT.get(h0) != 0) as u32 * 4);
            return Ok((pnavg, fl, rn, db));
        }
    }
}

impl<R: RegIo + Send + 'static, D: RegIo + Send + 'static, B: RegIo + Send + 'static> SpectrumSource for PlFft<R, D, B> {
    fn kind(&self) -> &'static str {
        "pl"
    }

    fn readout_s(&self) -> Option<f64> {
        Some(self.readout_s)
    }

    fn readout(&self) -> Option<ReadoutKind> {
        Some(PlFft::readout(self))
    }

    fn lengths(&self) -> &'static [u32] {
        if self.run_time_len() {
            ALL_LENS
        } else {
            LENS_1_0
        }
    }

    fn frame(&mut self, job: &Job) -> Result<SpectrumFrame, String> {
        let navg = job.navg.clamp(1, reg::NAVG_MAX);
        let n = if self.run_time_len() && len_field(job.n).is_some() { job.n } else { reg::N };
        self.configure(job.input, navg, n);
        let (navg, flags, rn, db) = if self.dma.is_some() { self.frame_dma(job, navg, n)? } else { self.frame_lite(job, navg, n)? };
        Ok(SpectrumFrame {
            source_id: job.input.source_id(),
            centre_hz: job.centre_hz,
            bin_hz: job.fs / rn as f64,
            navg: navg as u16,
            flags: flags as u8,
            power: Power::Db(db),
        })
    }

    fn idle(&mut self) {
        self.regs.wr(reg::CTRL, 0);
        self.regs.wr(reg::CMD, reg::cmd::ABORT.val(1));
        if let Some(dma) = self.dma.as_mut() {
            // a packet in progress completes into its transfer (~41 us), then
            // the DMA stops and a waiting result is dropped
            std::thread::sleep(Duration::from_millis(1));
            dma.ring.dmac.stop();
            self.regs.wr(reg::CMD, reg::cmd::STR_ABORT.val(1));
            dma.started = false;
        }
        self.cur = None;
    }
}

impl<R: RegIo, D: RegIo, B: RegIo> Drop for PlFft<R, D, B> {
    fn drop(&mut self) {
        self.regs.write32(reg::CTRL.offset, 0);
        self.regs.write32(reg::CMD.offset, reg::cmd::ABORT.val(1));
        if let Some(dma) = self.dma.as_ref() {
            std::thread::sleep(Duration::from_millis(1));
            dma.ring.dmac.stop();
            self.regs.write32(reg::CMD.offset, reg::cmd::STR_ABORT.val(1));
        }
    }
}

// ------------------------------------------------------------------ simulation

/// A plausible wideband spectrum: noise floor, a beacon, DATV carriers.
pub struct SimSpectrum {
    fs: f64,
    rng: u64,
    /// (offset Hz, symbol rate, level dBFS); symbol rate 0 = CW carrier.
    pub carriers: Vec<(f64, f64, f32)>,
    /// The noiseless shape in dB (computed when the rate changes).
    shape: Vec<f32>,
}

impl Default for SimSpectrum {
    fn default() -> Self {
        SimSpectrum {
            fs: 0.0,
            rng: 0x1234_5678_9ABC_DEF1,
            // offsets from the default LO 744.5 MHz: the DATV beacon
            // (10491.5 MHz), stations, a CW carrier; the narrowband
            // transponder's beacons at -5.0 / -4.5 MHz
            carriers: vec![
                (-3.0e6, 1.5e6, -62.0),
                (0.0, 333e3, -68.0),
                (1.25e6, 333e3, -66.0),
                (2.5e6, 1e6, -70.0),
                (3.6e6, 0.0, -50.0),
                (-4.995e6, 0.0, -78.0),
                (-4.75e6, 0.0, -80.0),
                (-4.505e6, 0.0, -78.0),
            ],
            shape: Vec::new(),
        }
    }
}

impl SimSpectrum {
    /// The noiseless spectrum in dB.
    fn model(&self, n: usize, bin: f64) -> Vec<f32> {
        (0..n)
            .map(|k| {
                let f = (k as f64 - n as f64 / 2.0) * bin;
                // AD9363 passband roll-off towards the band edges
                let edge = ((f.abs() / (self.fs / 2.0)).powi(8) * 20.0) as f32;
                let mut lin = 10f32.powf((-98.0 - edge) / 10.0);
                for &(fc, rs, lvl) in &self.carriers {
                    let d = (f - fc).abs();
                    let g = if rs == 0.0 {
                        (-(d / bin).powi(2) / 2.0).exp() as f32
                    } else {
                        let (a, r) = (0.35, rs / 2.0);
                        if d <= r * (1.0 - a) {
                            1.0
                        } else if d <= r * (1.0 + a) {
                            (0.5 * (1.0 + (std::f64::consts::PI * (d - r * (1.0 - a)) / (2.0 * a * r)).cos())) as f32
                        } else {
                            0.0
                        }
                    };
                    lin += g * 10f32.powf(lvl / 10.0);
                }
                10.0 * lin.log10()
            })
            .collect()
    }

    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn frame(&mut self, job: &Job) -> SpectrumFrame {
        std::thread::sleep(Duration::from_secs_f64(job.navg as f64 * fft_frame_s(job.fs, job.n)));
        let n = job.n.clamp(512, 4096) as usize;
        if self.fs != job.fs || self.shape.len() != n {
            self.fs = job.fs;
            self.shape = self.model(n, job.fs / n as f64);
        }
        // averaged exponential noise: ~5.6 dB / sqrt(navg) spread
        let spread = 2.0 * 5.6 / (job.navg.max(1) as f32).sqrt();
        let mut p = self.shape.clone();
        for v in p.iter_mut() {
            *v += (self.rand() + self.rand() + self.rand() - 1.5) * spread;
        }
        SpectrumFrame {
            source_id: job.input.source_id(),
            centre_hz: job.centre_hz,
            bin_hz: job.fs / n as f64,
            navg: job.navg as u16,
            flags: 1,
            power: Power::Db(p),
        }
    }
}

/// 4096-point complex FFT (radix 2), output FFT-shifted (index 2048 = DC).
pub struct Fft {
    n: usize,
    tw: Vec<[f32; 2]>,
    rev: Vec<usize>,
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two());
        let bits = n.trailing_zeros();
        let tw = (0..n / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
                [a.cos() as f32, a.sin() as f32]
            })
            .collect();
        let rev = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        Fft { n, tw, rev }
    }

    /// In place, natural order in and out.
    pub fn run(&self, x: &mut [[f32; 2]]) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i];
            if j > i {
                x.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for s in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let w = self.tw[k * step];
                    let (a, b) = (x[s + k], x[s + k + len / 2]);
                    let t = [b[0] * w[0] - b[1] * w[1], b[0] * w[1] + b[1] * w[0]];
                    x[s + k] = [a[0] + t[0], a[1] + t[1]];
                    x[s + k + len / 2] = [a[0] - t[0], a[1] - t[1]];
                }
            }
            len *= 2;
        }
    }
}

/// 4-term Blackman-Harris (the PL core's reset window).
pub fn blackman_harris(n: usize) -> Vec<f32> {
    let (a0, a1, a2, a3) = (0.35875, 0.48829, 0.14128, 0.01168);
    (0..n)
        .map(|i| {
            let x = 2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64;
            (a0 - a1 * x.cos() + a2 * (2.0 * x).cos() - a3 * (3.0 * x).cos()) as f32
        })
        .collect()
}

/// The simulated FFT: the wideband sources from [`SimSpectrum`], the nbiq
/// channels computed from the simulated core's samples ([`FakeNbiq::capture`])
/// with the core's window and level reference.
pub struct SimFft {
    pub wide: SimSpectrum,
    pub nbiq: Option<FakeNbiq>,
    fft: Fft,
    win: Vec<f32>,
    /// The lengths it offers ([`LENS_1_0`]: as an FFT core 1.0).
    pub lens: &'static [u32],
}

impl SimFft {
    pub fn new(nbiq: Option<FakeNbiq>) -> SimFft {
        SimFft { wide: SimSpectrum::default(), nbiq, fft: Fft::new(4096), win: blackman_harris(4096), lens: ALL_LENS }
    }

    /// The transform and window for N points.
    fn set_len(&mut self, n: usize) {
        if self.win.len() != n {
            self.fft = Fft::new(n);
            self.win = blackman_harris(n);
        }
    }
}

impl SpectrumSource for SimFft {
    fn kind(&self) -> &'static str {
        "sim"
    }

    fn frame(&mut self, job: &Job) -> Result<SpectrumFrame, String> {
        let Input::Nbiq(c) = job.input else { return Ok(self.wide.frame(job)) };
        let t0 = Instant::now();
        let n = job.n.clamp(512, 4096) as usize;
        self.set_len(n);
        let (iq, _, _) = self.nbiq.as_ref().and_then(|f| f.capture(c as usize, n * job.navg as usize)).ok_or("FFT: nbiq channel off")?;
        let mut acc = vec![0f64; n];
        let mut x = vec![[0f32; 2]; n];
        for f in iq.chunks_exact(2 * n) {
            for (k, v) in x.iter_mut().enumerate() {
                *v = [f[2 * k] as f32 * self.win[k], f[2 * k + 1] as f32 * self.win[k]];
            }
            self.fft.run(&mut x);
            for (k, v) in x.iter().enumerate() {
                acc[(k + n / 2) % n] += (v[0] * v[0] + v[1] * v[1]) as f64;
            }
        }
        let wsum: f64 = self.win.iter().map(|&w| w as f64).sum();
        let r = crate::nb::band::FS_AMP * wsum;
        let db: Vec<f32> = acc.iter().map(|&p| (10.0 * (p / job.navg as f64 / (r * r)).max(1e-30).log10()) as f32).collect();
        // as long as the core would take
        let t = job.navg as f64 * fft_frame_s(job.fs, job.n);
        if let Some(d) = Duration::from_secs_f64(t).checked_sub(t0.elapsed()) {
            std::thread::sleep(d);
        }
        Ok(SpectrumFrame {
            source_id: job.input.source_id(),
            centre_hz: job.centre_hz,
            bin_hz: job.fs / n as f64,
            navg: job.navg as u16,
            flags: 1,
            power: Power::Db(db),
        })
    }

    fn idle(&mut self) {}

    fn lengths(&self) -> &'static [u32] {
        self.lens
    }
}

// ------------------------------------------------------------------ thread

fn thread_cpu_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// What the API shows as the spectrum configuration (of the wideband
/// `spectrum` stream, and the time-sharing of all sources).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SpectrumInfo {
    pub display: crate::config::DisplayLevels,
    pub source: String,
    pub fps: f64,
    pub navg: u16,
    /// The transform length in use (= `bins`) and the configured one (a
    /// 1.0 core computes 4096 only).
    pub fft_len: u32,
    pub fft_len_config: u32,
    pub bins: usize,
    pub bin_hz: f64,
    pub centre_hz: f64,
    pub kind: &'static str,
    /// Every active source: name, stream, target / achieved rate, NAVG, load.
    pub sources: Vec<serde_json::Value>,
    /// Fraction of the FFT time in use.
    pub fft_load: f64,
    /// Per-frame overhead beyond the averaging (register writes, result
    /// readout, waiting), ms; the readout alone, ms (mean).
    pub overhead_ms: f64,
    pub readout_ms: Option<f64>,
    /// CPU time of the spectrum thread, % of one core (readout, dB, encoding).
    pub cpu_pct: f64,
    /// How the PL FFT's results are read ("dma", "axi-lite"; null: simulated).
    pub readout: Option<ReadoutKind>,
    /// Transform lengths the FFT computes.
    pub fft_lens: &'static [u32],
}

enum SpecCmd {
    Setup { fps: f64, n: u32, fs: f64, centre_hz: f64 },
    Shutdown,
}

pub struct Spectrum {
    pub info: Arc<Mutex<SpectrumInfo>>,
    tx: Mutex<Option<mpsc::Sender<SpecCmd>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Spectrum {
    /// The spectrum thread: the wideband view of rx0 at `cfg.fps` with
    /// `cfg.fft_len` points (`fs`, `centre_hz`: the ADC rate and the LO)
    /// and, with `nb`, the narrowband overview and zooms.
    pub fn spawn(
        mut src: Box<dyn SpectrumSource>,
        hub: Arc<Hub>,
        cfg: &crate::config::SpectrumCfg,
        fs: f64,
        centre_hz: f64,
        nb: Option<Arc<NbShared>>,
    ) -> Spectrum {
        src.idle();
        if let Some(nb) = &nb {
            *nb.fft_lens.lock().unwrap() = src.lengths();
        }
        let wide = Wide { fps: cfg.fps, n: fit_len(cfg.fft_len, src.lengths()), fs, centre_hz };
        let navg = Scheduler::navg_for(&wide.demand(), 1);
        let info = Arc::new(Mutex::new(SpectrumInfo {
            display: cfg.display.clone(),
            source: "rx0".into(),
            fps: wide.fps,
            navg: navg as u16,
            fft_len: wide.n,
            fft_len_config: cfg.fft_len,
            bins: wide.n as usize,
            bin_hz: fs / wide.n as f64,
            centre_hz,
            kind: src.kind(),
            sources: Vec::new(),
            fft_load: 0.0,
            overhead_ms: 0.0,
            readout_ms: None,
            cpu_pct: 0.0,
            readout: src.readout(),
            fft_lens: src.lengths(),
        }));
        let (tx, rx) = mpsc::channel();
        let inf = info.clone();
        let t = std::thread::Builder::new()
            .name("spectrum".into())
            .spawn(move || spectrum_thread(src, hub, inf, rx, nb, wide))
            .expect("spawn spectrum thread");
        Spectrum { info, tx: Mutex::new(Some(tx)), thread: Mutex::new(Some(t)) }
    }

    pub fn configure(&self, cfg: &crate::config::SpectrumCfg, fs: f64, centre_hz: f64) {
        self.info.lock().unwrap().display = cfg.display.clone();
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(SpecCmd::Setup { fps: cfg.fps, n: cfg.fft_len, fs, centre_hz });
        }
    }

    pub fn shutdown(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(SpecCmd::Shutdown);
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for Spectrum {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn info_json(i: &SpectrumInfo) -> serde_json::Value {
    let mut v = serde_json::to_value(i).unwrap();
    v["type"] = "spectrum.config".into();
    v
}

#[derive(Debug, Clone, Copy)]
struct Wide {
    fps: f64,
    n: u32,
    fs: f64,
    centre_hz: f64,
}

impl Wide {
    fn demand(&self) -> Demand {
        Demand { key: SrcKey::Wide, fps: self.fps, fs: self.fs, n: self.n }
    }
}

/// The transform length used for a configured one: the largest the source
/// computes up to it (a 1.0 core: 4096 only).
pub fn fit_len(n: u32, lens: &[u32]) -> u32 {
    lens.iter().copied().filter(|&l| l <= n).max().or_else(|| lens.iter().copied().min()).unwrap_or(reg::N)
}

/// Where a source's frames go.
#[derive(Debug, Clone, Copy)]
struct Target {
    input: Input,
    fs: f64,
    centre_hz: f64,
    n: u32,
    stream: Stream,
    client: Option<u64>,
}

fn stream_name(k: SrcKey) -> &'static str {
    match k {
        SrcKey::Wide => "spectrum",
        SrcKey::Overview => "nb.spectrum",
        SrcKey::Zoom(_) => "nb.zoom",
    }
}

/// The sources someone watches now.
fn demands(hub: &Hub, nb: Option<&NbShared>, wide: &Wide, lens: &[u32]) -> Vec<(Demand, Target)> {
    let mut v = Vec::new();
    if hub.subscribed(Stream::Spectrum) {
        v.push((
            wide.demand(),
            Target { input: Input::Rx(0), fs: wide.fs, centre_hz: wide.centre_hz, n: wide.n, stream: Stream::Spectrum, client: None },
        ));
    }
    if let Some(nb) = nb {
        let (fps, n) = {
            let c = nb.cfg.lock().unwrap();
            (c.fps, fit_len(c.fft_len, lens))
        };
        for f in nb.fft_sources() {
            let t = Target { input: Input::Nbiq(f.ch), fs: f.fs, centre_hz: f.centre_hz, n, stream: Stream::NbSpectrum, client: f.client };
            // the user channels' zooms are computed on the ARM from the
            // session's samples (nb::Engine): one 48 kS/s frame would hold
            // the PL FFT for 86 ms and break the 30 fps of the other views.
            // SrcKey::Zoom stays for a later shorter PL transform.
            if f.client.is_none() && hub.subscribed(Stream::NbSpectrum) {
                v.push((Demand { key: SrcKey::Overview, fps, fs: f.fs, n }, t));
            }
        }
    }
    v
}

fn spectrum_thread(
    mut src: Box<dyn SpectrumSource>,
    hub: Arc<Hub>,
    info: Arc<Mutex<SpectrumInfo>>,
    rx: mpsc::Receiver<SpecCmd>,
    nb: Option<Arc<NbShared>>,
    mut wide: Wide,
) {
    let t0 = Instant::now();
    let clock = || t0.elapsed().as_secs_f64();
    let mut sched = Scheduler::new();
    let mut active = false;
    let mut seq: std::collections::HashMap<SrcKey, u32> = Default::default();
    let mut errors = 0u32;
    let (mut cpu_t, mut cpu_last) = (Instant::now(), thread_cpu_ns());
    let (mut ro_sum, mut ro_n) = (0.0, 0u32);
    loop {
        if cpu_t.elapsed() >= Duration::from_secs(1) {
            let c = thread_cpu_ns();
            let mut i = info.lock().unwrap();
            i.cpu_pct = round((c - cpu_last) as f64 / 1e9 / cpu_t.elapsed().as_secs_f64() * 100.0, 2);
            i.overhead_ms = round(sched.overhead_s * 1e3, 3);
            i.readout_ms = (ro_n > 0).then(|| round(ro_sum / ro_n as f64 * 1e3, 3));
            (ro_sum, ro_n) = (0.0, 0);
            cpu_t = Instant::now();
            cpu_last = c;
        }
        let d = demands(&hub, nb.as_deref(), &wide, src.lengths());
        let now = clock();
        sched.update(now, &d.iter().map(|x| x.0).collect::<Vec<_>>());
        let pick = sched.pick(now);
        let wait = match pick {
            Pick::Wait(t) => {
                if sched.is_idle() && active {
                    src.idle();
                    active = false;
                    info.lock().unwrap().sources.clear();
                }
                // subscriptions are looked at again at least every 200 ms
                Some(Duration::from_secs_f64((t - now).clamp(0.0, 0.2)))
            }
            Pick::Run { .. } => None,
        };
        if let Some(w) = wait {
            match rx.recv_timeout(w) {
                Ok(SpecCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(SpecCmd::Setup { fps, n, fs, centre_hz }) => {
                    wide = Wide { fps, n: fit_len(n, src.lengths()), fs, centre_hz };
                    let mut i = info.lock().unwrap();
                    i.fps = fps;
                    i.fft_len = wide.n;
                    i.fft_len_config = n;
                    i.bins = wide.n as usize;
                    i.bin_hz = fs / wide.n as f64;
                    i.centre_hz = centre_hz;
                    i.navg = Scheduler::navg_for(&wide.demand(), sched.active().len().max(1)) as u16;
                    hub.publish_control(&[Stream::Spectrum], Message::Text(info_json(&i).to_string().into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            continue;
        }
        let Pick::Run { key, navg } = pick else { continue };
        let Some(&(_, tg)) = d.iter().find(|x| x.0.key == key) else { continue };
        active = true;
        let job = Job { input: tg.input, fs: tg.fs, centre_hz: tg.centre_hz, navg, n: tg.n };
        let start = clock();
        let r = src.frame(&job);
        let end = clock();
        if let Some(t) = src.readout_s() {
            ro_sum += t;
            ro_n += 1;
        }
        sched.done(key, start, end, r.is_ok());
        // what the API shows
        {
            let st = sched.stats(end);
            let mut i = info.lock().unwrap();
            if let Some(n) = sched.navg(SrcKey::Wide) {
                i.navg = n as u16;
            }
            i.fft_load = round(st.iter().map(|s| s.1.load).sum::<f64>(), 3);
            i.sources = st
                .iter()
                .map(|(k, s)| {
                    let f = d.iter().find(|x| x.0.key == *k).map(|x| x.1);
                    serde_json::json!({
                        "name": k.name(), "stream": stream_name(*k),
                        "id": f.map(|f| f.input.source_id()),
                        "centre_hz": f.map(|f| f.centre_hz), "fs": f.map(|f| f.fs),
                        "bins": f.map(|f| f.n), "bin_hz": f.map(|f| f.fs / f.n as f64),
                        "fps_target": s.fps_target, "fps_sched": round(s.fps_sched, 2), "fps": round(s.fps, 2), "navg": s.navg, "load": round(s.load, 3),
                    })
                })
                .collect();
        }
        let f = match r {
            Ok(f) => {
                errors = 0;
                f
            }
            Err(e) => {
                errors += 1;
                if errors == 1 || errors.is_multiple_of(100) {
                    hub.event("error", "spectrum", &e);
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let t = unix_us();
        let (mut centre, bin, navg, flags, src_id) = (f.centre_hz, f.bin_hz, f.navg, f.flags, f.source_id);
        if tg.stream == Stream::Spectrum {
            // the beacon lock: the scale shows dial frequencies (the
            // narrowband sources' centres are dial frequencies already)
            centre -= nb.as_ref().map(|n| n.beacon.correction()).unwrap_or(0.0);
        }
        let db = f.power.into_db();
        let sq = seq.entry(key).or_insert(0);
        let n = *sq;
        *sq = sq.wrapping_add(1);
        let enc = |o: SpecOpts| proto::spectrum(src_id, n, t, centre, bin, navg, flags, &db, o.bins, o.fmt);
        match tg.client {
            Some(c) => hub.publish_spectrum_to(c, tg.stream, enc),
            None => hub.publish_spectrum(tg.stream, enc),
        }
    }
    src.idle();
}

#[cfg(test)]
mod tests {
    use super::*;
    use plutosat_hw::{MockOp, MockRegs};
    use crate::fftsched::{Demand, Scheduler, SrcKey};

    #[test]
    fn scale() {
        // a full-scale tone: |X| = A_fs * sum(w) / 2^7 at SCALE_RX, one frame
        let a = A_FS_ADC * WINDOW_SUM / 128.0;
        let k = db_scale(0, 1, reg::SCALE_RX, A_FS_ADC, 4096);
        assert!((10.0 * ((a * a) as f32 * k).log10()).abs() < 1e-3);
        // NAVG 64, RSHIFT 6: the mean
        let k2 = db_scale(6, 64, reg::SCALE_RX, A_FS_ADC, 4096);
        assert!((k2 / k - 1.0).abs() < 1e-6);
        // nbiq: a full-scale tone (16384) at SCALE_NBIQ (shift 10) is 0 dB too
        let b = A_FS_NBIQ * WINDOW_SUM / 1024.0;
        let k3 = db_scale(0, 1, reg::SCALE_NBIQ, A_FS_NBIQ, 4096);
        assert!((10.0 * ((b * b) as f32 * k3).log10()).abs() < 1e-3);
    }

    #[test]
    fn fast_db() {
        let mut worst = 0f64;
        let mut x = 1u64;
        while x < u32::MAX as u64 / 3 {
            for v in [x, x + 1, x * 3 / 2, x | 0x5555] {
                let e = (db10_u32(v as u32) as f64 - 10.0 * (v as f64).log10()).abs();
                worst = worst.max(e);
            }
            x = x * 5 / 4 + 1;
        }
        assert!((db10_u32(u32::MAX) as f64 - 10.0 * (u32::MAX as f64).log10()).abs() < 3e-4);
        assert!(worst < 3e-4, "{worst}");
        assert_eq!(db10_u32(1), 0.0);
        assert!((db10_u32(1 << 20) - 60.206).abs() < 1e-3);
        let mut v = Vec::new();
        to_db([0u32, 100, 1 << 30].into_iter(), 1e-6, &mut v);
        assert_eq!(v[0], -200.0);
        assert!((v[1] + 40.0).abs() < 1e-3 && (v[2] - 10.0 * ((1u64 << 30) as f32 * 1e-6).log10()).abs() < 1e-3);
    }

    #[test]
    fn pl_fft_on_mock() {
        // a device model: START sets DONE after a few status reads; RESULT word
        // j holds a tone at j = 2048 + 100
        let tone = {
            let a = A_FS_ADC * WINDOW_SUM / 128.0 / 10.0; // -20 dBFS
            (a * a) as u32
        };
        let m = Arc::new(MockRegs::with_hook(reg::CORE.size, move |w, op| match op {
            MockOp::Write(o, v) if o == reg::CMD.offset && v & 1 != 0 => {
                w[reg::DONE.offset / 4] = 1;
                let navg = w[reg::NAVG.offset / 4];
                let rs = w[reg::RSHIFT.offset / 4];
                let ctrl = w[reg::CTRL.offset / 4];
                w[reg::RES_CFG.offset / 4] = navg << 16 | rs << 8 | (ctrl >> 4) & 3 | ((ctrl >> 8) & 7) << 4;
                w[reg::RES_SCALE.offset / 4] = w[reg::SCALE.offset / 4];
                for j in 0..4096 {
                    // sum over navg frames >> rshift
                    let p = if j == 2148 { tone as u64 } else { 2 };
                    w[reg::RESULT.offset / 4 + j] = ((p * navg as u64) >> rs) as u32;
                }
            }
            _ => {}
        }));
        m.poke(reg::CORE.id_offset, reg::CORE.id_value);
        let mut f = PlFft::new(m.clone(), None).unwrap();
        let navg = Scheduler::navg_for(&Demand { key: SrcKey::Wide, fps: 20.0, fs: 12e6, n: 4096 }, 1);
        assert_eq!(navg, 52);
        let job = Job { input: Input::Rx(0), fs: 12e6, centre_hz: 1e9, navg, n: 4096 };
        let fr = f.frame(&job).unwrap();
        assert_eq!(m.peek(reg::RSHIFT.offset), 5);
        assert_eq!(m.peek(reg::SCALE.offset), reg::SCALE_RX);
        assert_eq!(fr.navg, 52);
        let db = fr.power.into_db();
        assert_eq!(db.len(), 4096);
        assert!((db[2148] + 20.0).abs() < 0.1, "{}", db[2148]);
        assert!(db[0] < -80.0);
        assert!((fr.bin_hz - 2929.6875).abs() < 1e-9);
        // switch to the overview: CTRL (nbiq, NB_CH 4), ABORT, nbiq scale
        m.clear_log();
        let fr = f.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: 739.75e6, navg: 6, n: 4096 }).unwrap();
        assert_eq!(fr.source_id, 0x14);
        // the same word: a -20 dBFS tone at both scales (2048 / 2^7 = 16384 / 2^10)
        let db = fr.power.clone().into_db();
        assert!((db[2148] + 20.0).abs() < 0.1, "nbiq level {}", db[2148]);
        assert!((fr.bin_hz - 146.484375).abs() < 1e-9);
        let w = m.writes();
        let ctrl = reg::ctrl::SRC.val(reg::ctrl::src::NBIQ) | reg::ctrl::NB_CH.val(4);
        let i_ctrl = w.iter().position(|x| *x == (reg::CTRL.offset, ctrl)).expect("CTRL written");
        let i_abort = w.iter().position(|x| *x == (reg::CMD.offset, reg::cmd::ABORT.val(1))).expect("ABORT");
        let i_start = w.iter().position(|x| *x == (reg::CMD.offset, reg::cmd::START.val(1))).expect("START");
        assert!(i_ctrl < i_abort && i_abort < i_start);
        assert_eq!(m.peek(reg::SCALE.offset), reg::SCALE_NBIQ);
        // same source again: no ABORT
        m.clear_log();
        f.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: 739.75e6, navg: 6, n: 4096 }).unwrap();
        assert!(!m.writes().contains(&(reg::CMD.offset, reg::cmd::ABORT.val(1))));
        f.idle();
        assert_eq!(m.peek(reg::CTRL.offset), 0);
    }

    /// A device model of FFT core 1.1 with its result DMA: START publishes
    /// a result (SEQ = AVGS + 1) and streams it into the oldest queued
    /// transfer; axi_dmac holds two transfers.
    struct DmaModel {
        pending: std::collections::VecDeque<(u32, u32)>,
        next_id: u32,
        done: u32,
        avgs: u32,
        /// Stream an extra stale packet (an old SEQ) before the next one.
        stale: bool,
        ring: Arc<crate::rx::fake::SimMem>,
        ring_phys: u32,
    }

    fn dma_core(tone_bin: usize) -> (Arc<MockRegs>, Arc<MockRegs>, Arc<crate::rx::fake::SimMem>, Arc<Mutex<DmaModel>>) {
        use plutosat_hw::dma::reg as dr;
        const PHYS: u32 = 0x3F00_0000;
        let ring = Arc::new(crate::rx::fake::SimMem::new(1 << 20));
        let st = Arc::new(Mutex::new(DmaModel {
            pending: Default::default(), next_id: 0, done: 0, avgs: 0, stale: false, ring: ring.clone(), ring_phys: PHYS,
        }));
        let tone = {
            let a = A_FS_ADC * WINDOW_SUM / 128.0 / 10.0; // -20 dBFS at N = 4096
            (a * a) as u64
        };
        let s2 = st.clone();
        let regs = Arc::new(MockRegs::with_hook(reg::CORE.size, move |w, op| {
            let mut m = s2.lock().unwrap();
            match op {
                MockOp::Read(o, _) if o == reg::AVGS.offset => w[o / 4] = m.avgs,
                MockOp::Write(o, v) if o == reg::CMD.offset && v & 1 != 0 => {
                    let ctrl = w[reg::CTRL.offset / 4];
                    assert!(reg::ctrl::STREAM.get(ctrl) == 1 && reg::ctrl::RUN.get(ctrl) == 0, "single averages with STREAM");
                    let n = 4096u32 >> reg::ctrl::LEN.get(ctrl);
                    let navg = w[reg::NAVG.offset / 4];
                    let rs = w[reg::RSHIFT.offset / 4];
                    let mut packets = Vec::new();
                    if m.stale {
                        m.stale = false;
                        packets.push(m.avgs.wrapping_sub(3));
                    }
                    m.avgs += 1;
                    packets.push(m.avgs);
                    for seq in packets {
                        let h0 = 0xF5u64 | ((n.trailing_zeros() as u64) << 8) | (((ctrl >> 4) & 3) as u64) << 12
                            | (((ctrl >> 8) & 7) as u64) << 16 | (rs as u64) << 20 | (seq as u64) << 32;
                        let h1 = w[reg::SCALE.offset / 4] as u64 | (navg as u64) << 32;
                        let mut pkt = vec![h0, h1];
                        let word = |j: usize| -> u64 { if j == tone_bin * n as usize / 4096 { (tone * navg as u64) >> rs } else { (2 * navg as u64) >> rs } };
                        for b in 0..n as usize / 2 {
                            pkt.push(word(2 * b) | word(2 * b + 1) << 32);
                        }
                        let (id, dest) = m.pending.pop_front().expect("a transfer queued");
                        let off = (dest - m.ring_phys) as usize;
                        for (i, x) in pkt.iter().enumerate() {
                            m.ring.write64(off + 8 * i, *x);
                        }
                        m.done |= 1 << id;
                    }
                }
                _ => {}
            }
        }));
        regs.poke(reg::CORE.id_offset, reg::CORE.id_value);
        regs.poke(reg::CORE.version_offset, 0x0001_0100);
        regs.poke(reg::INFO.offset, 12 | 1 << 5 | 9 << 8);
        let s3 = st.clone();
        let dmac = Arc::new(MockRegs::with_hook(0x1000, move |w, op| {
            let mut m = s3.lock().unwrap();
            match op {
                MockOp::Write(dr::CONTROL, v) if v & 1 == 0 => m.pending.clear(),
                MockOp::Write(dr::TRANSFER_SUBMIT, v) if v & 1 != 0 => {
                    assert!(m.pending.len() < 2, "submitted to a full queue");
                    let id = m.next_id;
                    m.pending.push_back((id, w[dr::DEST_ADDRESS / 4]));
                    m.done &= !(1 << id);
                    m.next_id = (id + 1) % 4;
                    w[dr::TRANSFER_SUBMIT / 4] = 0;
                }
                MockOp::Read(dr::TRANSFER_ID, _) => w[dr::TRANSFER_ID / 4] = m.next_id,
                MockOp::Read(dr::TRANSFER_SUBMIT, _) => w[dr::TRANSFER_SUBMIT / 4] = (m.pending.len() >= 2) as u32,
                MockOp::Read(dr::TRANSFER_DONE, _) => w[dr::TRANSFER_DONE / 4] = m.done,
                _ => {}
            }
        }));
        dmac.poke(dr::IDENTIFICATION, dr::IDENT);
        (regs, dmac, ring, st)
    }

    #[test]
    fn pl_fft_result_dma() {
        let (regs, dmac, ring, st) = dma_core(2148);
        let mut f = PlFft::with_dma(regs.clone(), Some((dmac.clone(), ring.clone(), 0x3F00_0000)), None).unwrap();
        assert_eq!(PlFft::readout(&f), ReadoutKind::Dma);
        assert_eq!(SpectrumSource::lengths(&f), &[512, 1024, 2048, 4096]);
        for n in [4096u32, 1024, 512, 2048, 4096] {
            let fr = f.frame(&Job { input: Input::Rx(0), fs: 12e6, centre_hz: 1e9, navg: 8, n }).unwrap();
            assert_eq!(fr.navg, 8);
            assert!((fr.bin_hz - 12e6 / n as f64).abs() < 1e-9);
            let db = fr.power.into_db();
            assert_eq!(db.len(), n as usize);
            let k = 2148 * n as usize / 4096;
            // a -20 dBFS tone gives the same word at every N (the default
            // schedule shifts log2(4096 / N) bits less): -20 dB at every N
            assert!((db[k] + 20.0).abs() < 0.1, "N {n}: {}", db[k]);
            // both transfers queued again
            assert_eq!(st.lock().unwrap().pending.len(), 2, "N {n}");
            assert_eq!(f.dma_stats().unwrap().2, 2);
        }
        // CTRL.LEN follows N, no AXI-Lite RESULT reads
        assert_eq!(reg::ctrl::LEN.get(regs.peek(reg::CTRL.offset)), reg::ctrl::len::N4096);
        let lite = |o: &MockOp| matches!(o, MockOp::Read(a, _) if (reg::RESULT.offset..reg::RESULT.offset + 0x4000).contains(a));
        assert!(!regs.log().iter().any(lite), "no RESULT reads with the DMA");
        // a stale packet ahead of the new one is skipped
        st.lock().unwrap().stale = true;
        let fr = f.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: 739.75e6, navg: 2, n: 1024 }).unwrap();
        assert_eq!((fr.source_id, fr.power.len()), (0x14, 1024));
        assert_eq!(f.dma_stats().unwrap().0, 1);
        // idle: the DMA stops; the next frame starts it again
        f.idle();
        assert!(st.lock().unwrap().pending.is_empty());
        f.frame(&Job { input: Input::Rx(0), fs: 12e6, centre_hz: 1e9, navg: 1, n: 4096 }).unwrap();
        assert_eq!(st.lock().unwrap().pending.len(), 2);
        // a 1.0 core: AXI-Lite and 4096 only, even with the DMA maps
        regs.poke(reg::CORE.version_offset, 0x0001_0000);
        let f = PlFft::with_dma(regs.clone(), Some((dmac, ring, 0x3F00_0000)), None).unwrap();
        assert_eq!(PlFft::readout(&f), ReadoutKind::AxiLite);
        assert_eq!(SpectrumSource::lengths(&f), &[4096]);
        assert_eq!(fit_len(1024, SpectrumSource::lengths(&f)), 4096);
        assert_eq!(fit_len(1000, &crate::config::FFT_LENS), 512);
        assert_eq!(fit_len(3000, &crate::config::FFT_LENS), 2048);
    }

    #[test]
    fn sim_fft_of_a_tone_on_an_nbiq_channel() {
        use crate::nb::band::Band;
        use crate::nb::hw::{Plan, OVERVIEW_CH};
        let fake = FakeNbiq::new(Band::tone(739.76e6, -30.0), 744.5e6, 12e6);
        let hw = fake.open().unwrap();
        let plan = Plan::new(12e6, crate::nb::hw::CHANNELS).unwrap();
        hw.program(OVERVIEW_CH, &plan.overview, 1, plutosat_dsp::nbiq::finc_for(739.75e6 - 744.5e6, 12e6));
        let mut s = SimFft::new(Some(fake.clone()));
        let fr = s.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: fake.centre(4), navg: 2, n: 4096 }).unwrap();
        let db = fr.power.into_db();
        let (k, peak) = db.iter().enumerate().fold((0, f32::MIN), |a, (k, &v)| if v > a.1 { (k, v) } else { a });
        let f = fake.centre(4) + (k as f64 - 2048.0) * 600e3 / 4096.0;
        assert!((f - 739.76e6).abs() < 150.0, "{f}");
        assert!((peak + 30.0).abs() < 1.5, "{peak}");
    }
}
