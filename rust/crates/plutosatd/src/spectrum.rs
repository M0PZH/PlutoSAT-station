//! Spectrum: the [`SpectrumSource`] trait, the PL FFT driver ([`PlFft`],
//! `fft/` in PlutoSAT, `regs/fft.toml`), a simulated source and the thread
//! that broadcasts frames to the subscribed clients (only while someone
//! watches; the FFT core is left idle otherwise).

use crate::hub::{Hub, SpecOpts, Stream};
use crate::proto;
use crate::util::unix_us;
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
    /// 0 = rx0.
    pub source_id: u8,
    pub centre_hz: f64,
    pub bin_hz: f64,
    pub navg: u16,
    /// proto spectrum flags: bit 0 simulated, bit 1 FFT overflow, bit 2 saturated.
    pub flags: u8,
    pub power: Power,
}

/// What a source runs at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpectrumSetup {
    pub bins: usize,
    pub bin_hz: f64,
    pub navg: u16,
}

/// A source of spectra (the PL FFT, a simulation, later others).
pub trait SpectrumSource: Send {
    /// "pl" or "sim".
    fn kind(&self) -> &'static str;
    /// Configure for `fps` frames per second of a signal sampled at
    /// `fs` around `centre_hz`.
    fn setup(&mut self, fps: f64, fs: f64, centre_hz: f64) -> SpectrumSetup;
    /// The next frame (blocks for about one averaging period).
    fn frame(&mut self) -> Result<SpectrumFrame, String>;
    /// Stop (nobody watches).
    fn idle(&mut self);
}

// ------------------------------------------------------------------ PL FFT

/// Sum of the reset window (4-term Blackman-Harris) / 2^17 (fft/README).
pub const WINDOW_SUM: f64 = 1469.1;
/// Full-scale amplitude of the 12-bit ADC sources.
pub const A_FS_ADC: f64 = 2048.0;

/// Driver of the PL spectrum analyser on any register region.
pub struct PlFft<R: RegIo> {
    regs: R,
    _uio: Option<plutosat_hw::Uio>,
    fs: f64,
    centre: f64,
    navg: u32,
    /// Sleep between start and the expected end of an average.
    avg_s: f64,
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
    reg::N as f64 / fs + 533e-6
}

/// dB of a result word: `10 log10(w * k)` with `k` from [`db_scale`].
pub fn db_scale(rshift: u32, navg: u32, scale: u32) -> f32 {
    let shift: u32 = (0..12).map(|s| (scale >> (2 * s)) & 3).sum();
    let r = A_FS_ADC * WINDOW_SUM / 2f64.powi(shift as i32);
    (2f64.powi(rshift as i32) / navg.max(1) as f64 / (r * r)) as f32
}

impl<R: RegIo> PlFft<R> {
    pub fn new(regs: R, uio: Option<plutosat_hw::Uio>) -> Result<Self, String> {
        let id = regs.read32(reg::CORE.id_offset);
        if id != reg::CORE.id_value {
            return Err(format!("fft core not found (ID {id:08x})"));
        }
        Ok(PlFft { regs, _uio: uio, fs: 12e6, centre: 0.0, navg: 1, avg_s: 0.0 })
    }
}

impl<R: RegIo + Send> SpectrumSource for PlFft<R> {
    fn kind(&self) -> &'static str {
        "pl"
    }

    fn setup(&mut self, fps: f64, fs: f64, centre_hz: f64) -> SpectrumSetup {
        self.fs = fs;
        self.centre = centre_hz;
        let t = fft_frame_s(fs);
        // one average fills ~90 % of the frame period
        self.navg = ((0.9 / fps / t) as u32).clamp(1, reg::NAVG_MAX);
        self.avg_s = self.navg as f64 * t;
        let rshift = (31 - self.navg.leading_zeros()).min(reg::RSHIFT_MAX);
        let d = &self.regs;
        d.wr(reg::CTRL, reg::ctrl::SRC.val(reg::ctrl::src::RX0));
        d.wr(reg::CMD, reg::cmd::ABORT.val(1));
        d.wr(reg::NAVG, self.navg);
        d.wr(reg::SCALE, reg::SCALE_RX);
        d.wr(reg::RSHIFT, rshift);
        d.wr(reg::FLAGS, 0xF);
        SpectrumSetup { bins: reg::N as usize, bin_hz: fs / reg::N as f64, navg: self.navg as u16 }
    }

    fn frame(&mut self) -> Result<SpectrumFrame, String> {
        let d = &self.regs;
        d.wr(reg::CMD, reg::cmd::START.val(1));
        std::thread::sleep(Duration::from_secs_f64(self.avg_s));
        let deadline = Instant::now() + Duration::from_secs_f64(1.0 + 2.0 * self.avg_s);
        while d.rd(reg::DONE) & 1 == 0 {
            if Instant::now() > deadline {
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
        let n = reg::N as usize;
        let mut w = Vec::with_capacity(n);
        for j in 0..n {
            w.push(d.read32(reg::RESULT.offset + 4 * j));
        }
        // the result is read: DONE can be cleared by the next START
        let k = db_scale(reg::res_cfg::RSHIFT.get(cfg), reg::res_cfg::NAVG.get(cfg), scale);
        let db: Vec<f32> = w.iter().map(|&x| if x == 0 { -200.0 } else { 10.0 * (x as f32 * k).log10() }).collect();
        let mut fl = 0;
        if reg::flags::FFT_OVF.get(flags) != 0 {
            fl |= 2;
        }
        if reg::flags::SAT.get(flags) != 0 {
            fl |= 4;
        }
        Ok(SpectrumFrame {
            source_id: 0,
            centre_hz: self.centre,
            bin_hz: self.fs / n as f64,
            navg: reg::res_cfg::NAVG.get(cfg) as u16,
            flags: fl,
            power: Power::Db(db),
        })
    }

    fn idle(&mut self) {
        self.regs.wr(reg::CTRL, 0);
        self.regs.wr(reg::CMD, reg::cmd::ABORT.val(1));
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
    centre: f64,
    navg: u32,
    period: f64,
    rng: u64,
    /// (offset Hz, symbol rate, level dBFS); symbol rate 0 = CW carrier.
    pub carriers: Vec<(f64, f64, f32)>,
    /// The noiseless shape in dB (computed at set-up).
    shape: Vec<f32>,
}

impl Default for SimSpectrum {
    fn default() -> Self {
        SimSpectrum {
            fs: 12e6,
            centre: 0.0,
            navg: 64,
            period: 1.0 / 15.0,
            rng: 0x1234_5678_9ABC_DEF1,
            carriers: vec![(-4.5e6, 1.5e6, -62.0), (0.0, 333e3, -68.0), (1.25e6, 333e3, -66.0), (2.5e6, 1e6, -70.0), (3.6e6, 0.0, -50.0)],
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
}

impl SpectrumSource for SimSpectrum {
    fn kind(&self) -> &'static str {
        "sim"
    }

    fn setup(&mut self, fps: f64, fs: f64, centre_hz: f64) -> SpectrumSetup {
        self.fs = fs;
        self.centre = centre_hz;
        self.period = 1.0 / fps;
        self.shape.clear();
        self.navg = ((0.9 / fps / fft_frame_s(fs)) as u32).clamp(1, 256);
        SpectrumSetup { bins: 4096, bin_hz: fs / 4096.0, navg: self.navg as u16 }
    }

    fn frame(&mut self) -> Result<SpectrumFrame, String> {
        std::thread::sleep(Duration::from_secs_f64(self.period * 0.9));
        let n = 4096;
        let bin = self.fs / n as f64;
        if self.shape.len() != n {
            self.shape = self.model(n, bin);
        }
        // averaged exponential noise: ~5.6 dB / sqrt(navg) spread
        let spread = 2.0 * 5.6 / (self.navg as f32).sqrt();
        let mut p = self.shape.clone();
        for v in p.iter_mut() {
            *v += (self.rand() + self.rand() + self.rand() - 1.5) * spread;
        }
        Ok(SpectrumFrame { source_id: 0, centre_hz: self.centre, bin_hz: bin, navg: self.navg as u16, flags: 1, power: Power::Db(p) })
    }

    fn idle(&mut self) {}
}

// ------------------------------------------------------------------ thread

/// What the API shows as the spectrum configuration.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SpectrumInfo {
    pub source: String,
    pub fps: f64,
    pub navg: u16,
    pub bins: usize,
    pub bin_hz: f64,
    pub centre_hz: f64,
    pub kind: &'static str,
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
    pub fn spawn(mut src: Box<dyn SpectrumSource>, hub: Arc<Hub>, fps: f64, fs: f64, centre_hz: f64) -> Spectrum {
        let s = src.setup(fps, fs, centre_hz);
        src.idle();
        let info = Arc::new(Mutex::new(SpectrumInfo {
            source: "rx0".into(),
            fps,
            navg: s.navg,
            bins: s.bins,
            bin_hz: s.bin_hz,
            centre_hz,
            kind: src.kind(),
        }));
        let (tx, rx) = mpsc::channel();
        let inf = info.clone();
        let t = std::thread::Builder::new()
            .name("spectrum".into())
            .spawn(move || spectrum_thread(src, hub, inf, rx))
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

fn spectrum_thread(mut src: Box<dyn SpectrumSource>, hub: Arc<Hub>, info: Arc<Mutex<SpectrumInfo>>, rx: mpsc::Receiver<SpecCmd>) {
    let mut active = false;
    let mut seq = 0u32;
    let mut next = Instant::now();
    let mut errors = 0u32;
    loop {
        let watched = hub.subscribed(Stream::Spectrum);
        let wait = if watched { Duration::ZERO } else { Duration::from_millis(200) };
        match rx.recv_timeout(wait) {
            Ok(SpecCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                src.idle();
                return;
            }
            Ok(SpecCmd::Setup { fps, fs, centre_hz }) => {
                let s = src.setup(fps, fs, centre_hz);
                if !active {
                    src.idle();
                }
                let mut i = info.lock().unwrap();
                i.fps = fps;
                i.navg = s.navg;
                i.bins = s.bins;
                i.bin_hz = s.bin_hz;
                i.centre_hz = centre_hz;
                hub.publish_control(&[Stream::Spectrum], Message::Text(info_json(&i).to_string().into()));
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !watched {
            if active {
                src.idle();
                active = false;
            }
            continue;
        }
        active = true;
        let period = Duration::from_secs_f64(1.0 / info.lock().unwrap().fps);
        let f = match src.frame() {
            Ok(f) => {
                errors = 0;
                f
            }
            Err(e) => {
                errors += 1;
                if errors == 1 || errors.is_multiple_of(100) {
                    hub.event("error", "spectrum", &e);
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let t = unix_us();
        let (centre, bin, navg, flags, src_id) = (f.centre_hz, f.bin_hz, f.navg, f.flags, f.source_id);
        let db = f.power.into_db();
        hub.publish_spectrum(|o: SpecOpts| proto::spectrum(src_id, seq, t, centre, bin, navg, flags, &db, o.bins, o.fmt));
        seq = seq.wrapping_add(1);
        // pace to the frame rate
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plutosat_hw::{MockOp, MockRegs};

    #[test]
    fn scale() {
        // a full-scale tone: |X| = A_fs * sum(w) / 2^7 at SCALE_RX, one frame
        let a = A_FS_ADC * WINDOW_SUM / 128.0;
        let k = db_scale(0, 1, reg::SCALE_RX);
        assert!((10.0 * ((a * a) as f32 * k).log10()).abs() < 1e-3);
        // NAVG 64, RSHIFT 6: the mean
        let k2 = db_scale(6, 64, reg::SCALE_RX);
        assert!((k2 / k - 1.0).abs() < 1e-6);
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
                w[reg::RES_CFG.offset / 4] = navg << 16 | rs << 8;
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
        let s = f.setup(20.0, 12e6, 1e9);
        assert_eq!(s.navg, 51);
        assert_eq!(m.peek(reg::RSHIFT.offset), 5);
        assert_eq!(m.peek(reg::SCALE.offset), reg::SCALE_RX);
        let fr = f.frame().unwrap();
        assert_eq!(fr.navg, 51);
        let db = fr.power.into_db();
        assert_eq!(db.len(), 4096);
        assert!((db[2148] + 20.0).abs() < 0.1, "{}", db[2148]);
        assert!(db[0] < -80.0);
        assert!((fr.bin_hz - 2929.6875).abs() < 1e-9);
        f.idle();
        assert_eq!(m.peek(reg::CTRL.offset), 0);
    }
}
