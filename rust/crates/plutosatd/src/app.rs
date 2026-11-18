//! The daemon's state: configuration, sessions, the hub, the RX slots, the
//! radio and the spectrum; and the choice of hardware (board or simulated).

use crate::auth::Sessions;
use crate::config::{Config, RadioCfg, RxConfig};
use crate::hub::{Hub, SLOTS};
use crate::nb::band::Band;
use crate::nb::fake::FakeNbiq;
use crate::nb::hw::{BoardNbiq, NbFactory, NbiqHw};
use crate::nb::Nb;
use crate::queue::Limits;
use crate::radio::{BoardRadio, Radio, SimRadio};
use crate::rx::driver::{probe_board_version, BoardDevice};
use crate::rx::fake::{FakeRxDevice, FakeSignal, Synth, TsSource};
use crate::rx::slot::{HwFactory, Slot};
use crate::spectrum::{BoardFft, SimFft, Spectrum, SpectrumSource};
use crate::tx::driver::{BoardTx, TxHw};
use crate::tx::fake::FakeTxDevice;
use crate::tx::slot::{TxFactory, TxSlot};
use crate::nbtx::driver::{IqTxFactory, IqTxHw};
use crate::nbtx::fake::{FakeIqTx, LoopParams};
use crate::nbtx::slot::NbTx;
use plutosat_dsp::modcod::Modcod;
use std::sync::{Arc, Mutex};

/// The hardware the daemon drives.
pub struct Hardware {
    pub kind: &'static str,
    /// The receive slots' factories (None: the slot is not available).
    pub rx: Vec<Option<HwFactory>>,
    /// The DVB-S2 receiver core's VERSION when known (two slots from 2.0).
    pub rx_version: Option<u32>,
    pub spectrum: Box<dyn SpectrumSource>,
    pub radio: Arc<dyn Radio>,
    /// The simulated receiver (sim mode, tests).
    pub fake: Option<FakeRxDevice>,
    /// The nbiq core (None: not in the bitstream).
    pub nbiq: Option<NbFactory>,
    /// The simulated nbiq core (sim mode, tests).
    pub fake_nbiq: Option<FakeNbiq>,
    /// The DVB-S2 transmitter (None: not in the bitstream).
    pub tx: Option<TxFactory>,
    /// The DVB-S2 transmitter core's VERSION when known (8PSK and short
    /// frames from 1.2).
    pub tx_version: Option<u32>,
    /// The simulated transmitter (sim mode, tests): loops its signal into
    /// the simulated receiver.
    pub fake_tx: Option<FakeTxDevice>,
    /// The narrowband IQ transmitter (None: not in the bitstream).
    pub nbtx: Option<IqTxFactory>,
    /// The simulated one (sim mode, tests): plays into the simulated
    /// narrowband receiver.
    pub fake_iqtx: Option<FakeIqTx>,
    /// The simulated LNB's drift (sim mode with `sim_lnb_*`).
    pub sim_lnb: Option<Arc<crate::beacon::sim::SimLnb>>,
}

/// The simulated RADE station (`hardware.sim_rade_*`): the speech encoded
/// once at start; None (a warning) without RADE in this build.
#[cfg(feature = "rade")]
pub fn sim_rade_signal(h: &crate::config::HwCfg, lnb_lo_hz: f64) -> Result<Option<crate::nb::band::Signal>, String> {
    use crate::nb::band::{Kind, Signal, Wave};
    if !crate::recorder::rade_available() {
        tracing::warn!("hardware.sim_rade_speech: {}: no simulated RADE station", crate::recorder::RADE_UNAVAILABLE);
        return Ok(None);
    }
    let (rate, x) = crate::recorder::store::read_wav(std::path::Path::new(&h.sim_rade_speech)).map_err(|e| format!("hardware.sim_rade_speech {}: {e}", h.sim_rade_speech))?;
    if rate != 16000 {
        return Err(format!("hardware.sim_rade_speech {}: {rate} Hz (16 kHz mono 16-bit needed)", h.sim_rade_speech));
    }
    let speech: Vec<f32> = x.iter().map(|&v| v as f32 / 32768.0).collect();
    let (iq, _) = plutosat_rade::native::encode_iq(&speech, None);
    let len_s = iq.len() as f64 / 8000.0;
    if h.sim_rade_period_s < len_s + 1.0 {
        return Err(format!("hardware.sim_rade_period_s {} shorter than the over ({len_s:.1} s) + 1 s", h.sim_rade_period_s));
    }
    tracing::info!("sim: RADE station at {:.4} MHz, {len_s:.1} s every {} s", h.sim_rade_downlink_hz / 1e6, h.sim_rade_period_s);
    Ok(Some(Signal { freq_hz: h.sim_rade_downlink_hz - lnb_lo_hz, level_dbfs: h.sim_rade_level_dbfs, kind: Kind::Wave { iq: Wave(std::sync::Arc::new(iq)), period_s: h.sim_rade_period_s }, seed: 77 }))
}

#[cfg(not(feature = "rade"))]
pub fn sim_rade_signal(_h: &crate::config::HwCfg, _lnb_lo_hz: f64) -> Result<Option<crate::nb::band::Signal>, String> {
    tracing::warn!("hardware.sim_rade_speech: {}: no simulated RADE station", crate::recorder::RADE_UNAVAILABLE);
    Ok(None)
}

impl Hardware {
    /// The board: the cores the bitstream has (rx1 with RX core 2.0, whose
    /// version is read at start-up; the spectrum falls back to the
    /// simulation without the FFT core).
    pub fn board(cfg: &Config) -> Hardware {
        let root = plutosat_hw::SysRoot::default();
        let (rx, rx_version) = if plutosat_hw::Uio::find(&root, "dvbs2-rx").is_some() {
            let v = probe_board_version();
            let slots = rx_slots(v);
            match v {
                Some(v) => tracing::info!("dvbs2-rx core version {v:08x}: {slots} receive slot(s)"),
                None => tracing::warn!("dvbs2-rx: no core version read; rx0 only"),
            }
            (slot_factories(&BoardDevice::board(), slots), v)
        } else {
            tracing::warn!("no dvbs2-rx UIO device: rx0 not available");
            (vec![None, None], None)
        };
        let spectrum: Box<dyn SpectrumSource> = match BoardFft::open(cfg.spectrum.dma) {
            Ok(f) => Box::new(f),
            Err(e) => {
                tracing::warn!("PL FFT not available ({e}): simulated spectrum");
                Box::new(SimFft::new(None))
            }
        };
        let nbiq: Option<NbFactory> = if plutosat_hw::Uio::find(&root, "nbiq").is_some() {
            Some(Arc::new(|| BoardNbiq::open().map(|r| Box::new(r) as Box<dyn NbiqHw>)))
        } else {
            tracing::warn!("no nbiq UIO device: narrowband receive not available");
            None
        };
        let (tx, tx_version): (Option<TxFactory>, _) = if plutosat_hw::Uio::find(&root, "dvbs2-tx").is_some() {
            let v = crate::tx::driver::probe_board_version();
            if let Some(v) = v {
                tracing::info!("dvbs2-tx core version {v:08x}");
            }
            (Some(Arc::new(|| BoardTx::open().map(|r| Box::new(r) as Box<dyn TxHw>))), v)
        } else {
            tracing::warn!("no dvbs2-tx UIO device: no transmit slot");
            (None, None)
        };
        Hardware {
            kind: "board",
            rx,
            rx_version,
            spectrum,
            radio: Arc::new(BoardRadio::new(cfg.radio.manage)),
            fake: None,
            nbiq,
            fake_nbiq: None,
            tx,
            tx_version,
            fake_tx: None,
            nbtx: crate::nbtx::hw::board_factory(),
            fake_iqtx: None,
            sim_lnb: None,
        }
    }

    /// Simulated hardware: the fake DVB-S2 receiver with the signal of
    /// `[hardware]` (sim_*), a simulated spectrum and radio.
    pub fn sim(cfg: &Config) -> Result<Hardware, String> {
        let h = &cfg.hardware;
        let modcod: Modcod = h.sim_modcod.parse().map_err(|e| format!("hardware.sim_modcod: {e}"))?;
        let mut sig = FakeSignal {
            modcod,
            pilots: h.sim_pilots,
            sym_rate: h.sim_sym_rate,
            gold: 0,
            offset_hz: h.sim_offset_hz,
            esn0_db: h.sim_esn0_db,
            adc_rate: cfg.radio.adc_rate_hz,
            ts: TsSource::Null,
        };
        let rate = sig.useful_rate();
        sig.ts = if h.sim_ts.is_empty() {
            TsSource::Synth(Box::new(Synth::new(rate)))
        } else {
            let data = std::fs::read(&h.sim_ts).map_err(|e| format!("{}: {e}", h.sim_ts))?;
            let t = TsSource::file(data, rate * 0.8);
            if let TsSource::File { rate_bps, .. } = &t {
                if *rate_bps > rate {
                    tracing::warn!("{}: {:.0} bit/s does not fit the simulated channel ({rate:.0} bit/s)", h.sim_ts, rate_bps);
                }
            }
            t
        };
        let fake = FakeRxDevice::new(sig);
        match h.sim_rx_core.as_str() {
            "2.1" => {}
            "2.0" => fake.set_version(0x0002_0000),
            "1.4" => fake.set_version(0x0001_0402),
            v => return Err(format!("hardware.sim_rx_core '{v}' (\"2.1\", \"2.0\" or \"1.4\")")),
        }
        let tx_version = match h.sim_tx_core.as_str() {
            "1.2" => plutosat_dsp::dvbs2::tx::VERSION_8PSK,
            "1.1" => plutosat_dsp::dvbs2::tx::VERSION_CIC,
            v => return Err(format!("hardware.sim_tx_core '{v}' (\"1.2\" or \"1.1\")")),
        };
        if h.sim2_enabled {
            // a second signal on the air (for rx1)
            let modcod: Modcod = h.sim2_modcod.parse().map_err(|e| format!("hardware.sim2_modcod: {e}"))?;
            let mut s2 = FakeSignal {
                modcod,
                pilots: h.sim2_pilots,
                sym_rate: h.sim2_sym_rate,
                gold: 0,
                offset_hz: h.sim2_offset_hz,
                esn0_db: h.sim2_esn0_db,
                adc_rate: cfg.radio.adc_rate_hz,
                ts: TsSource::Null,
            };
            s2.ts = TsSource::Synth(Box::new(Synth::new(s2.useful_rate())));
            fake.add_signal(s2);
        }
        let mut band = Band::qo100(cfg.radio.lnb_lo_hz);
        if !h.sim_rade_speech.is_empty() {
            band.signals.extend(sim_rade_signal(h, cfg.radio.lnb_lo_hz)?);
        }
        let nb = FakeNbiq::new(band, cfg.radio.rx_lo_hz, cfg.radio.adc_rate_hz);
        match h.sim_nbiq_core.as_str() {
            "2.1" => {}
            "2.0" => nb.set_core(0x0002_0000, crate::nb::hw::CHANNELS_2_0),
            v => return Err(format!("hardware.sim_nbiq_core '{v}' (\"2.1\" or \"2.0\")")),
        }
        let mut hw = Self::with_fakes(fake, nb.clone());
        if let Some(t) = &hw.fake_tx {
            t.set_version(tx_version);
            hw.tx_version = Some(tx_version);
        }
        if let Some(f) = hw.fake_iqtx.as_ref() {
            *f.params.lock().unwrap() = LoopParams { if_shift_hz: cfg.nbtx.xpdr_offset_hz - cfg.radio.lnb_lo_hz, loss_db: h.sim_nbtx_loss_db };
        }
        match h.sim_fft.as_str() {
            "1.1" => {}
            "1.0" => {
                let mut f = SimFft::new(Some(nb));
                f.lens = crate::spectrum::LENS_1_0;
                hw.spectrum = Box::new(f);
            }
            v => return Err(format!("hardware.sim_fft '{v}' (\"1.1\" or \"1.0\")")),
        }
        let lnb = crate::beacon::sim::SimLnb::new(h.sim_lnb_offset_hz, h.sim_lnb_drift_hz_s, h.sim_lnb_walk_hz, 1);
        if !lnb.is_zero() {
            hw.set_sim_lnb(Arc::new(lnb));
        }
        Ok(hw)
    }

    /// Every simulated receiver gets the simulated LNB's drift.
    pub fn set_sim_lnb(&mut self, lnb: Arc<crate::beacon::sim::SimLnb>) {
        if let Some(f) = &self.fake_nbiq {
            f.set_lnb(lnb.clone());
        }
        if let Some(f) = &self.fake {
            f.set_lnb(lnb.clone());
        }
        self.sim_lnb = Some(lnb);
    }

    /// Simulated hardware around a given fake receiver (and the simulated
    /// QO-100 narrowband band at the default LO).
    /// (See also [`sim_rade_signal`].)
    pub fn with_fake(fake: FakeRxDevice) -> Hardware {
        let r = RadioCfg::default();
        Self::with_fakes(fake, FakeNbiq::new(Band::qo100(r.lnb_lo_hz), r.rx_lo_hz, r.adc_rate_hz))
    }

    /// Simulated hardware around a given fake receiver (its version as set
    /// now: two slots from 2.0) and nbiq core.
    pub fn with_fakes(fake: FakeRxDevice, nb: FakeNbiq) -> Hardware {
        let v = fake.version();
        let rx = slot_factories(&fake.device(), rx_slots(Some(v)));
        let n = nb.clone();
        let nbiq: NbFactory = Arc::new(move || n.open().map(|r| Box::new(r) as Box<dyn NbiqHw>));
        let ftx = FakeTxDevice::new(crate::config::FS_SYSTEM, Some(fake.clone()));
        let f2 = ftx.clone();
        let tx: TxFactory = Arc::new(move || f2.open().map(|r| Box::new(r) as Box<dyn TxHw>));
        let radio: Arc<dyn Radio> = Arc::new(SimRadio::default());
        let r = RadioCfg::default();
        let iq = FakeIqTx::new(nb.tx_loop(), radio.clone(), 48000.0, 24000, LoopParams {
            if_shift_hz: crate::nbtx::NbTxCfg::default().xpdr_offset_hz - r.lnb_lo_hz,
            loss_db: crate::config::HwCfg::default().sim_nbtx_loss_db,
        });
        let i2 = iq.clone();
        let nbtx: IqTxFactory = Arc::new(move || i2.open().map(|h| Box::new(h) as Box<dyn IqTxHw>));
        Hardware {
            nbtx: Some(nbtx),
            fake_iqtx: Some(iq),
            tx: Some(tx),
            tx_version: Some(ftx.version()),
            fake_tx: Some(ftx),
            kind: "sim",
            rx,
            rx_version: Some(v),
            spectrum: Box::new(SimFft::new(Some(nb.clone()))),
            radio,
            fake: Some(fake),
            nbiq: Some(nbiq),
            fake_nbiq: Some(nb),
            sim_lnb: None,
        }
    }
}

/// Receive slots available with a receiver core of this version (rx0 also
/// when unknown: its start reports what is wrong).
fn rx_slots(version: Option<u32>) -> usize {
    version.map(plutosat_dsp::dvbs2::rx::core_slots).unwrap_or(1).clamp(1, SLOTS as usize)
}

/// The slot factories of a shared receiver device: the first `n`
/// available, the rest not.
fn slot_factories<R, D, B>(dev: &Arc<crate::rx::driver::RxDevice<R, D, B>>, n: usize) -> Vec<Option<HwFactory>>
where
    R: plutosat_hw::RegIo + Send + 'static,
    D: plutosat_hw::RegIo + Send + 'static,
    B: plutosat_hw::RegIo + Send + 'static,
{
    (0..SLOTS as usize).map(|s| (s < n).then(|| dev.factory(s))).collect()
}

/// End-to-end latency of the media messages: from reading the DMA packet
/// that completed an access unit to the end of its WebSocket write.
#[derive(Debug, Default)]
pub struct Latency {
    pub count: u64,
    pub sum_us: u64,
    pub max_us: u64,
    /// 0.5 ms buckets up to 100 ms (the last one: more).
    pub hist: Vec<u64>,
}

impl Latency {
    pub fn record(&mut self, us: i64) {
        let us = us.max(0) as u64;
        if self.hist.is_empty() {
            self.hist = vec![0; 201];
        }
        self.count += 1;
        self.sum_us += us;
        self.max_us = self.max_us.max(us);
        self.hist[((us / 500) as usize).min(200)] += 1;
    }

    fn percentile(&self, p: f64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let want = (p * self.count as f64).ceil() as u64;
        let mut acc = 0;
        for (i, n) in self.hist.iter().enumerate() {
            acc += n;
            if acc >= want {
                return Some((i as f64 + 1.0) * 0.5);
            }
        }
        None
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "count": self.count,
            "mean_ms": (self.count > 0).then(|| self.sum_us as f64 / self.count as f64 / 1000.0),
            "p50_ms": self.percentile(0.5),
            "p99_ms": self.percentile(0.99),
            "max_ms": self.max_us as f64 / 1000.0,
        })
    }
}

pub struct App {
    pub cfg: Mutex<Config>,
    pub sessions: Sessions,
    pub hub: Arc<Hub>,
    pub slots: Vec<Slot>,
    pub radio: Arc<dyn Radio>,
    pub spectrum: Spectrum,
    pub hardware: &'static str,
    /// The DVB-S2 receiver core's VERSION when known.
    pub rx_version: Option<u32>,
    /// The DVB-S2 transmitter core's VERSION when known.
    pub tx_version: Option<u32>,
    pub fake: Option<FakeRxDevice>,
    pub fake_nbiq: Option<FakeNbiq>,
    /// The simulated LNB's drift (sim).
    pub sim_lnb: Option<Arc<crate::beacon::sim::SimLnb>>,
    pub nb: Nb,
    /// The background FT8 / FT4 decoder.
    pub ft8: crate::ft8d::Ft8d,
    /// The background narrowband recorder.
    pub recorder: crate::recorder::Recorder,
    /// The DATV transmit slot(s) (one).
    pub tx: Vec<TxSlot>,
    pub fake_tx: Option<FakeTxDevice>,
    /// Narrowband transmit.
    pub nbtx: NbTx,
    pub fake_iqtx: Option<FakeIqTx>,
    /// Which transmit path holds the DAC.
    pub dac: Arc<crate::dac::DacOwner>,
    /// The HTTPS certificate (PEM) for GET /cert.pem (None without TLS).
    pub cert_pem: Mutex<Option<String>>,
    pub latency: Mutex<Latency>,
    /// The same for narrowband audio: ring read -> end of the WebSocket write.
    pub nb_latency: Mutex<Latency>,
}

impl App {
    /// The receiver core decodes this code (unknown core: QPSK normal
    /// frames only).
    pub fn rx_receives(&self, m: plutosat_dsp::modcod::Modcod) -> bool {
        self.rx_version.map_or(m.basic(), |v| plutosat_dsp::dvbs2::rx::core_receives(v, m))
    }

    /// A slot configuration's fixed code against the receiver core (400:
    /// 8PSK / short frames on a core before 2.1).
    pub fn check_rx_code(&self, c: &crate::config::RxConfig) -> Result<(), String> {
        match (c.fixed_code(), self.rx_version) {
            (Some(m), Some(v)) if !plutosat_dsp::dvbs2::rx::core_receives(v, m) => Err(format!(
                "{m}: 8PSK and short FECFRAMEs need RX core 2.1 (VERSION >= 0x{:08x}; this one 0x{v:08x})",
                plutosat_dsp::dvbs2::rx::VERSION_8PSK
            )),
            _ => Ok(()),
        }
    }

    /// The same for the transmitter (TX core 1.2).
    pub fn check_tx_code(&self, c: &crate::config::TxConfig) -> Result<(), String> {
        let m = c.modcod();
        match self.tx_version {
            Some(v) if !plutosat_dsp::dvbs2::tx::core_transmits(v, m) => Err(format!(
                "{m}: 8PSK and short FECFRAMEs need TX core 1.2 (VERSION >= 0x{:08x}; this one 0x{v:08x})",
                plutosat_dsp::dvbs2::tx::VERSION_8PSK
            )),
            _ => Ok(()),
        }
    }

    pub fn new(cfg: Config, hw: Hardware) -> Arc<App> {
        let hub = Arc::new(Hub::new(Limits::from(&cfg.ws)));
        if let Err(e) = hw.radio.apply(&cfg.radio, None) {
            tracing::error!("AD9363 set-up: {e}");
        }
        // nothing of ours transmits yet: TX1 to the idle attenuation (the
        // driver's default after a reboot is 10 dB)
        let idle = cfg.tx.idle_atten_db.max(cfg.nbtx.idle_atten_db);
        match hw.radio.tx_idle_at_start(idle) {
            Ok(Some(was)) => tracing::info!("AD9363 TX attenuation {was} -> {idle} dB (idle)"),
            Ok(None) => {}
            Err(e) => tracing::warn!("AD9363 idle TX attenuation: {e}"),
        }
        let mut rx = hw.rx.into_iter();
        let slots: Vec<Slot> = (0..SLOTS)
            .map(|n| {
                let s = cfg.slot(n as usize);
                Slot::new(n, s.rx.clone(), s.udp.clone(), cfg.radio.adc_rate_hz, hub.clone(), rx.next().flatten())
            })
            .collect();
        let beacon = Arc::new(crate::beacon::Shared::new(cfg.beacon.clone()));
        for s in &slots {
            let _ = s.shared.beacon.set(beacon.clone());
        }
        let nb = Nb::with_beacon(cfg.nb.clone(), cfg.radio.clone(), hub.clone(), hw.nbiq, beacon);
        let ft8 = crate::ft8d::Ft8d::new(cfg.ft8.clone(), hub.clone(), nb.shared.clone());
        let recorder = crate::recorder::Recorder::new(cfg.recorder.clone(), hub.clone(), nb.shared.clone());
        let dac = crate::dac::DacOwner::new();
        let txf = hw.tx.map(|f| crate::dac::guard_tx_factory(f, dac.clone()));
        let tx = vec![TxSlot::new(0, cfg.tx.clone(), cfg.radio.adc_rate_hz, hub.clone(), hw.radio.clone(), txf)];
        let nbtx = NbTx::new(cfg.nbtx.clone(), cfg.radio.adc_rate_hz, hub.clone(), hw.radio.clone(), dac.clone(), hw.nbtx);
        let spectrum = Spectrum::spawn(
            hw.spectrum,
            hub.clone(),
            &cfg.spectrum,
            cfg.radio.adc_rate_hz,
            cfg.radio.rx_lo_hz,
            Some(nb.shared.clone()),
        );
        Arc::new(App {
            sessions: Sessions::new(cfg.auth.clone()),
            cfg: Mutex::new(cfg),
            hub,
            slots,
            radio: hw.radio,
            spectrum,
            hardware: hw.kind,
            rx_version: hw.rx_version,
            tx_version: hw.tx_version,
            fake: hw.fake,
            fake_nbiq: hw.fake_nbiq,
            sim_lnb: hw.sim_lnb,
            nb,
            ft8,
            recorder,
            tx,
            fake_tx: hw.fake_tx,
            nbtx,
            fake_iqtx: hw.fake_iqtx,
            dac,
            cert_pem: Mutex::new(None),
            latency: Mutex::new(Latency::default()),
            nb_latency: Mutex::new(Latency::default()),
        })
    }

    /// Start the slots configured with `auto_start`.
    pub async fn auto_start(&self) {
        for s in &self.slots {
            let auto = s.shared.cfg.lock().unwrap().auto_start;
            if auto && s.shared.available {
                if let Err(e) = s.start().await {
                    tracing::error!("rx{}: auto start: {e}", s.shared.slot);
                }
            }
        }
    }

    /// Slot `n` with configuration `cfg` and the other slot as it runs:
    /// both symbol rates together within what the shared receiver takes
    /// (RX core 2.0, [`plutosat_dsp::dvbs2::rx::SYM_RATE_TOTAL_MAX`]).
    pub fn check_sym_rate_total(&self, n: usize, cfg: &RxConfig) -> Result<(), String> {
        let adc = self.slots[n].shared.adc_rate;
        let (_, _, sr) = cfg.decimation(adc)?;
        for (o, s) in self.slots.iter().enumerate() {
            if o == n || !s.shared.running.load(std::sync::atomic::Ordering::SeqCst) {
                continue;
            }
            let other = s.shared.cfg.lock().unwrap().decimation(adc)?.2;
            if sr + other > plutosat_dsp::dvbs2::rx::SYM_RATE_TOTAL_MAX {
                return Err(crate::rx::driver::sym_rate_total_error(n, sr, other));
            }
        }
        Ok(())
    }

    pub fn radio_cfg(&self) -> RadioCfg {
        self.cfg.lock().unwrap().radio.clone()
    }

    /// Stop everything and leave the hardware idle.
    pub fn shutdown(&self) {
        // the transmitter first: nothing may stay on air
        for t in &self.tx {
            t.shutdown();
        }
        self.nbtx.shutdown();
        self.hub.close_all();
        for s in &self.slots {
            s.shutdown();
        }
        self.ft8.shutdown();
        self.recorder.shutdown();
        self.nb.shutdown();
        self.spectrum.shutdown();
    }
}
