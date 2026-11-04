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
use plutosat_hw::{CoreDev, RegIo, RegIoExt, UioMap};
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
}

// ------------------------------------------------------------------ PL FFT

/// Sum of the reset window (4-term Blackman-Harris) / 2^17 (fft/README).
pub const WINDOW_SUM: f64 = 1469.1;
/// Full-scale amplitude of the 12-bit ADC sources.
pub const A_FS_ADC: f64 = 2048.0;

/// How the 4096 result words get to the ARM. Now: AXI-Lite reads of the
/// RESULT window ([`AxiLiteReadout`]); later a result DMA over an HP port
/// (a ring the core writes) can implement this instead.
pub trait Readout<R: RegIo>: Send {
    /// Copy the published result (DONE is set) into `out` (4096 words).
    fn read(&mut self, regs: &R, out: &mut [u32]) -> Result<(), String>;
}

/// The RESULT window over AXI-Lite: 4096 single-word reads (~1-2 ms).
pub struct AxiLiteReadout;

impl<R: RegIo> Readout<R> for AxiLiteReadout {
    fn read(&mut self, regs: &R, out: &mut [u32]) -> Result<(), String> {
        for (j, w) in out.iter_mut().enumerate() {
            *w = regs.read32(reg::RESULT.offset + 4 * j);
        }
        Ok(())
    }
}

/// Driver of the PL spectrum analyser on any register region.
pub struct PlFft<R: RegIo> {
    regs: R,
    _uio: Option<plutosat_hw::Uio>,
    /// What the core is set to (input, NAVG).
    cur: Option<(Input, u32)>,
    readout: Box<dyn Readout<R>>,
    words: Vec<u32>,
    /// Time of the last result readout, s (statistics).
    pub readout_s: f64,
}

pub type BoardFft = PlFft<UioMap>;

impl BoardFft {
    /// Open and lock the `fft` UIO device (absent in bitstreams without it).
    pub fn open() -> Result<BoardFft, String> {
        let dev = CoreDev::open(&reg::CORE).map_err(|e| e.to_string())?;
        let CoreDev { uio, regs, .. } = dev;
        PlFft::new(regs, Some(uio))
    }
}

/// Spectra per second at an input rate (fft/README "Performance").
pub fn fft_frame_s(fs: f64) -> f64 {
    crate::fftsched::fft_frame_s(fs)
}

/// Full-scale amplitude of the nbiq channels at their default gain 8.
pub const A_FS_NBIQ: f64 = 16384.0;

/// dB of a result word: `10 log10(w * k)` with `k` from [`db_scale`];
/// `a_fs`: the input's full-scale amplitude ([`A_FS_ADC`] for rx0 / rx1,
/// [`A_FS_NBIQ`] for the nbiq channels), so 0 dB is a full-scale ADC tone
/// for every source.
pub fn db_scale(rshift: u32, navg: u32, scale: u32, a_fs: f64) -> f32 {
    let shift: u32 = (0..12).map(|s| (scale >> (2 * s)) & 3).sum();
    let r = a_fs * WINDOW_SUM / 2f64.powi(shift as i32);
    (2f64.powi(rshift as i32) / navg.max(1) as f64 / (r * r)) as f32
}

impl<R: RegIo> PlFft<R> {
    pub fn new(regs: R, uio: Option<plutosat_hw::Uio>) -> Result<Self, String> {
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("fft core not found (ID {id:08x})"));
        }
        Ok(PlFft { regs, _uio: uio, cur: None, readout: Box::new(AxiLiteReadout), words: vec![0; reg::N as usize], readout_s: 0.0 })
    }

    /// Set the input and NAVG; a source switch aborts whatever runs
    /// (fft/README: CTRL, then CMD.ABORT).
    fn configure(&mut self, input: Input, navg: u32) {
        if self.cur == Some((input, navg)) {
            return;
        }
        let d = &self.regs;
        let (src, scale) = match input {
            Input::Rx(n) => (reg::ctrl::SRC.val(n as u32), reg::SCALE_RX),
            Input::Nbiq(c) => (reg::ctrl::SRC.val(reg::ctrl::src::NBIQ) | reg::ctrl::NB_CH.val(c as u32), reg::SCALE_NBIQ),
        };
        let rshift = (31 - navg.max(1).leading_zeros()).min(reg::RSHIFT_MAX);
        d.wr(reg::CTRL, src);
        if self.cur.map(|c| c.0) != Some(input) {
            d.wr(reg::CMD, reg::cmd::ABORT.val(1));
        }
        d.wr(reg::NAVG, navg);
        d.wr(reg::SCALE, scale);
        d.wr(reg::RSHIFT, rshift);
        d.wr(reg::FLAGS, 0xF);
        self.cur = Some((input, navg));
    }
}

impl<R: RegIo + Send + 'static> SpectrumSource for PlFft<R> {
    fn kind(&self) -> &'static str {
        "pl"
    }

    fn readout_s(&self) -> Option<f64> {
        Some(self.readout_s)
    }

    fn frame(&mut self, job: &Job) -> Result<SpectrumFrame, String> {
        let navg = job.navg.clamp(1, reg::NAVG_MAX);
        self.configure(job.input, navg);
        let avg_s = navg as f64 * fft_frame_s(job.fs);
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
        let want_src = match job.input {
            Input::Rx(n) => n as u32,
            Input::Nbiq(_) => reg::ctrl::src::NBIQ,
        };
        if reg::res_cfg::SRC.get(cfg) != want_src {
            return Err(format!("FFT: result of source {} (wanted {want_src})", reg::res_cfg::SRC.get(cfg)));
        }
        let n = reg::N as usize;
        let t_read = Instant::now();
        let mut w = std::mem::take(&mut self.words);
        let r = self.readout.read(&self.regs, &mut w);
        self.readout_s = t_read.elapsed().as_secs_f64();
        // the result is read: DONE can be cleared by the next START
        let a_fs = if matches!(job.input, Input::Nbiq(_)) { A_FS_NBIQ } else { A_FS_ADC };
        let k = db_scale(reg::res_cfg::RSHIFT.get(cfg), reg::res_cfg::NAVG.get(cfg), scale, a_fs);
        let db: Vec<f32> = w.iter().map(|&x| if x == 0 { -200.0 } else { 10.0 * (x as f32 * k).log10() }).collect();
        self.words = w;
        r?;
        let mut fl = 0;
        if reg::flags::FFT_OVF.get(flags) != 0 {
            fl |= 2;
        }
        if reg::flags::SAT.get(flags) != 0 {
            fl |= 4;
        }
        Ok(SpectrumFrame {
            source_id: job.input.source_id(),
            centre_hz: job.centre_hz,
            bin_hz: job.fs / n as f64,
            navg: reg::res_cfg::NAVG.get(cfg) as u16,
            flags: fl,
            power: Power::Db(db),
        })
    }

    fn idle(&mut self) {
        self.regs.wr(reg::CTRL, 0);
        self.regs.wr(reg::CMD, reg::cmd::ABORT.val(1));
        self.cur = None;
    }
}

impl<R: RegIo> Drop for PlFft<R> {
    fn drop(&mut self) {
        self.regs.write32(reg::CTRL.offset, 0);
        self.regs.write32(reg::CMD.offset, reg::cmd::ABORT.val(1));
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
        std::thread::sleep(Duration::from_secs_f64(job.navg as f64 * fft_frame_s(job.fs)));
        let n = 4096;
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
}

impl SimFft {
    pub fn new(nbiq: Option<FakeNbiq>) -> SimFft {
        SimFft { wide: SimSpectrum::default(), nbiq, fft: Fft::new(4096), win: blackman_harris(4096) }
    }
}

impl SpectrumSource for SimFft {
    fn kind(&self) -> &'static str {
        "sim"
    }

    fn frame(&mut self, job: &Job) -> Result<SpectrumFrame, String> {
        let Input::Nbiq(c) = job.input else { return Ok(self.wide.frame(job)) };
        let t0 = Instant::now();
        let n = 4096;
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
        let t = job.navg as f64 * fft_frame_s(job.fs);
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
    pub source: String,
    pub fps: f64,
    pub navg: u16,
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
}

enum SpecCmd {
    Setup { fps: f64, fs: f64, centre_hz: f64 },
    Shutdown,
}

pub struct Spectrum {
    pub info: Arc<Mutex<SpectrumInfo>>,
    tx: Mutex<Option<mpsc::Sender<SpecCmd>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Spectrum {
    /// The spectrum thread: the wideband view of rx0 at `fps` (`fs`,
    /// `centre_hz`: the ADC rate and the LO) and, with `nb`, the
    /// narrowband overview and zooms.
    pub fn spawn(mut src: Box<dyn SpectrumSource>, hub: Arc<Hub>, fps: f64, fs: f64, centre_hz: f64, nb: Option<Arc<NbShared>>) -> Spectrum {
        src.idle();
        let navg = Scheduler::navg_for(&Demand { key: SrcKey::Wide, fps, fs }, 1);
        let info = Arc::new(Mutex::new(SpectrumInfo {
            source: "rx0".into(),
            fps,
            navg: navg as u16,
            bins: reg::N as usize,
            bin_hz: fs / reg::N as f64,
            centre_hz,
            kind: src.kind(),
            sources: Vec::new(),
            fft_load: 0.0,
            overhead_ms: 0.0,
            readout_ms: None,
            cpu_pct: 0.0,
        }));
        let (tx, rx) = mpsc::channel();
        let inf = info.clone();
        let t = std::thread::Builder::new()
            .name("spectrum".into())
            .spawn(move || spectrum_thread(src, hub, inf, rx, nb, Wide { fps, fs, centre_hz }))
            .expect("spawn spectrum thread");
        Spectrum { info, tx: Mutex::new(Some(tx)), thread: Mutex::new(Some(t)) }
    }

    pub fn configure(&self, fps: f64, fs: f64, centre_hz: f64) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(SpecCmd::Setup { fps, fs, centre_hz });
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
    fs: f64,
    centre_hz: f64,
}

/// Where a source's frames go.
#[derive(Debug, Clone, Copy)]
struct Target {
    input: Input,
    fs: f64,
    centre_hz: f64,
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
fn demands(hub: &Hub, nb: Option<&NbShared>, wide: &Wide) -> Vec<(Demand, Target)> {
    let mut v = Vec::new();
    if hub.subscribed(Stream::Spectrum) {
        v.push((
            Demand { key: SrcKey::Wide, fps: wide.fps, fs: wide.fs },
            Target { input: Input::Rx(0), fs: wide.fs, centre_hz: wide.centre_hz, stream: Stream::Spectrum, client: None },
        ));
    }
    if let Some(nb) = nb {
        let fps = nb.cfg.lock().unwrap().fps;
        for f in nb.fft_sources() {
            let t = Target { input: Input::Nbiq(f.ch), fs: f.fs, centre_hz: f.centre_hz, stream: Stream::NbSpectrum, client: f.client };
            // the user channels' zooms are computed on the ARM from the
            // session's samples (nb::Engine): one 48 kS/s frame would hold
            // the PL FFT for 86 ms and break the 30 fps of the other views.
            // SrcKey::Zoom stays for a later shorter PL transform.
            if f.client.is_none() && hub.subscribed(Stream::NbSpectrum) {
                v.push((Demand { key: SrcKey::Overview, fps, fs: f.fs }, t));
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
        let d = demands(&hub, nb.as_deref(), &wide);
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
                Ok(SpecCmd::Setup { fps, fs, centre_hz }) => {
                    wide = Wide { fps, fs, centre_hz };
                    let mut i = info.lock().unwrap();
                    i.fps = fps;
                    i.bin_hz = fs / i.bins as f64;
                    i.centre_hz = centre_hz;
                    i.navg = Scheduler::navg_for(&Demand { key: SrcKey::Wide, fps, fs }, sched.active().len().max(1)) as u16;
                    hub.publish_control(&[Stream::Spectrum], Message::Text(info_json(&i).to_string().into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            continue;
        }
        let Pick::Run { key, navg } = pick else { continue };
        let Some(&(_, tg)) = d.iter().find(|x| x.0.key == key) else { continue };
        active = true;
        let job = Job { input: tg.input, fs: tg.fs, centre_hz: tg.centre_hz, navg };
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
                        "bin_hz": f.map(|f| f.fs / 4096.0),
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
        let (centre, bin, navg, flags, src_id) = (f.centre_hz, f.bin_hz, f.navg, f.flags, f.source_id);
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
        let k = db_scale(0, 1, reg::SCALE_RX, A_FS_ADC);
        assert!((10.0 * ((a * a) as f32 * k).log10()).abs() < 1e-3);
        // NAVG 64, RSHIFT 6: the mean
        let k2 = db_scale(6, 64, reg::SCALE_RX, A_FS_ADC);
        assert!((k2 / k - 1.0).abs() < 1e-6);
        // nbiq: a full-scale tone (16384) at SCALE_NBIQ (shift 10) is 0 dB too
        let b = A_FS_NBIQ * WINDOW_SUM / 1024.0;
        let k3 = db_scale(0, 1, reg::SCALE_NBIQ, A_FS_NBIQ);
        assert!((10.0 * ((b * b) as f32 * k3).log10()).abs() < 1e-3);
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
        let navg = Scheduler::navg_for(&Demand { key: SrcKey::Wide, fps: 20.0, fs: 12e6 }, 1);
        assert_eq!(navg, 52);
        let job = Job { input: Input::Rx(0), fs: 12e6, centre_hz: 1e9, navg };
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
        let fr = f.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: 739.75e6, navg: 6 }).unwrap();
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
        f.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: 739.75e6, navg: 6 }).unwrap();
        assert!(!m.writes().contains(&(reg::CMD.offset, reg::cmd::ABORT.val(1))));
        f.idle();
        assert_eq!(m.peek(reg::CTRL.offset), 0);
    }

    #[test]
    fn sim_fft_of_a_tone_on_an_nbiq_channel() {
        use crate::nb::band::Band;
        use crate::nb::hw::{Plan, OVERVIEW_CH};
        let fake = FakeNbiq::new(Band::tone(739.76e6, -30.0), 744.5e6, 12e6);
        let hw = fake.open().unwrap();
        let plan = Plan::new(12e6).unwrap();
        hw.program(OVERVIEW_CH, &plan.overview, 1, plutosat_dsp::nbiq::finc_for(739.75e6 - 744.5e6, 12e6));
        let mut s = SimFft::new(Some(fake.clone()));
        let fr = s.frame(&Job { input: Input::Nbiq(4), fs: 600e3, centre_hz: fake.centre(4), navg: 2 }).unwrap();
        let db = fr.power.into_db();
        let (k, peak) = db.iter().enumerate().fold((0, f32::MIN), |a, (k, &v)| if v > a.1 { (k, v) } else { a });
        let f = fake.centre(4) + (k as f64 - 2048.0) * 600e3 / 4096.0;
        assert!((f - 739.76e6).abs() < 150.0, "{f}");
        assert!((peak + 30.0).abs() < 1.5, "{peak}");
    }
}
