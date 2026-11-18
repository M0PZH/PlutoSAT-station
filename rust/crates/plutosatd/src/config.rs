//! Configuration file (TOML) and the run-time configuration objects of the
//! REST API. Every key has a default; see `station/docs/api.md` section 5.

use crate::rx::scan::ScanCfg;
use crate::rx::watchdog::WatchdogCfg;
use plutosat_dsp::modcod::Modcod;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub http: HttpCfg,
    pub auth: AuthCfg,
    pub radio: RadioCfg,
    pub rx0: SlotCfg,
    pub rx1: SlotCfg,
    pub spectrum: SpectrumCfg,
    pub nb: NbCfg,
    pub ft8: Ft8Cfg,
    pub recorder: RecorderCfg,
    pub tx: TxCfg,
    pub nbtx: crate::nbtx::NbTxCfg,
    pub beacon: crate::beacon::BeaconCfg,
    pub ws: WsCfg,
    pub hardware: HwCfg,
}


impl Config {
    /// Load a TOML file; a missing file gives the defaults.
    pub fn load(path: &Path) -> Result<Config, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::parse(&s).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn parse(s: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(s).map_err(|e| e.to_string())?;
        c.ft8 = c.ft8.normalised();
        c.radio.validate()?;
        for (i, s) in [&c.rx0, &c.rx1].iter().enumerate() {
            s.rx.validate(c.radio.adc_rate_hz).map_err(|e| format!("rx{i}: {e}"))?;
            s.udp.validate().map_err(|e| format!("rx{i}.udp: {e}"))?;
        }
        c.spectrum.validate()?;
        c.nb.validate().map_err(|e| format!("nb: {e}"))?;
        c.ft8.validate().map_err(|e| format!("ft8: {e}"))?;
        c.recorder = c.recorder.normalised();
        c.recorder.validate().map_err(|e| format!("recorder: {e}"))?;
        c.tx.validate(c.radio.adc_rate_hz).map_err(|e| format!("tx: {e}"))?;
        c.nbtx.validate().map_err(|e| format!("nbtx: {e}"))?;
        c.beacon.validate().map_err(|e| format!("beacon: {e}"))?;
        c.hardware.validate().map_err(|e| format!("hardware: {e}"))?;
        Ok(c)
    }

    pub fn slot(&self, n: usize) -> &SlotCfg {
        if n == 0 {
            &self.rx0
        } else {
            &self.rx1
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HttpCfg {
    pub listen: String,
    /// Directory with the front-end build ("" = do not serve files).
    pub web_root: String,
    /// "off" (plain HTTP), "on" (tls_cert / tls_key), "auto" (those, or a
    /// self-signed certificate made once and kept next to the config file).
    pub tls: String,
    /// PEM certificate chain and private key.
    pub tls_cert: String,
    pub tls_key: String,
    /// With TLS: plain HTTP on this address redirects to HTTPS ("" = off).
    pub redirect_listen: String,
}

impl Default for HttpCfg {
    fn default() -> Self {
        HttpCfg {
            listen: "0.0.0.0:8080".into(),
            web_root: String::new(),
            tls: "off".into(),
            tls_cert: String::new(),
            tls_key: String::new(),
            redirect_listen: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AuthCfg {
    /// Empty: everyone is `user` without logging in.
    pub user_password: String,
    /// Empty: no admin login possible.
    pub admin_password: String,
    pub session_ttl_h: f64,
    /// Role needed to configure / start / stop DATV slots: "user" or "admin".
    pub rx_control_role: String,
}

impl Default for AuthCfg {
    fn default() -> Self {
        AuthCfg {
            user_password: String::new(),
            admin_password: String::new(),
            session_ttl_h: 168.0,
            rx_control_role: "user".into(),
        }
    }
}

/// AD9363 settings (global, admin only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RadioCfg {
    pub rx_lo_hz: f64,
    pub adc_rate_hz: f64,
    pub rf_bandwidth_hz: f64,
    /// "manual" | "slow_attack" | "fast_attack" | "hybrid"
    pub gain_mode: String,
    pub gain_db: f64,
    /// false: never touch the AD9363.
    pub manage: bool,
    /// LNB local oscillator: RF (downlink) = IF + lnb_lo_hz. Only for
    /// display; one frequency plan for all users.
    pub lnb_lo_hz: f64,
}

impl Default for RadioCfg {
    fn default() -> Self {
        RadioCfg {
            rx_lo_hz: 744.5e6,
            adc_rate_hz: 12e6,
            rf_bandwidth_hz: 12e6, // the NB transponder sits at -5.0..-4.5 MHz from the default LO
            gain_mode: "slow_attack".into(),
            gain_db: 40.0,
            manage: true,
            lnb_lo_hz: 9750e6,
        }
    }
}

impl RadioCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !(70e6..=6e9).contains(&self.rx_lo_hz) {
            return Err(format!("rx_lo_hz {} outside 70 MHz .. 6 GHz", self.rx_lo_hz));
        }
        if !(2.1e6..=61.44e6).contains(&self.adc_rate_hz) {
            return Err(format!("adc_rate_hz {} outside 2.1 .. 61.44 MS/s", self.adc_rate_hz));
        }
        if !(200e3..=56e6).contains(&self.rf_bandwidth_hz) {
            return Err(format!("rf_bandwidth_hz {} outside 200 kHz .. 56 MHz", self.rf_bandwidth_hz));
        }
        if !["manual", "slow_attack", "fast_attack", "hybrid"].contains(&self.gain_mode.as_str()) {
            return Err(format!("gain_mode '{}' (manual, slow_attack, fast_attack, hybrid)", self.gain_mode));
        }
        if !(-10.0..=77.0).contains(&self.gain_db) {
            return Err(format!("gain_db {} outside -10 .. 77", self.gain_db));
        }
        if !(0.0..=100e9).contains(&self.lnb_lo_hz) {
            return Err(format!("lnb_lo_hz {} outside 0 .. 100 GHz", self.lnb_lo_hz));
        }
        Ok(())
    }
}

/// MODCOD of a slot: a fixed one (a normal-frame [`Modcod`]: the frame
/// size is the configuration's `short`) or the software scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModcodSel {
    Auto,
    Fixed(Modcod),
}

impl ModcodSel {
    /// The fixed code with the frame size (None: auto, or a MODCOD without
    /// a short code).
    pub fn code(self, short: bool) -> Option<Modcod> {
        match self {
            ModcodSel::Fixed(m) => m.with_short(short),
            ModcodSel::Auto => None,
        }
    }

    /// The fixed MODCOD has no code of this frame size (short 9/10).
    pub fn check_short(self, short: bool) -> Result<(), String> {
        match self {
            ModcodSel::Fixed(m) if m.with_short(short).is_none() => Err(format!("modcod {}: no short FECFRAME (short 9/10 does not exist)", m.name())),
            _ => Ok(()),
        }
    }
}

impl Serialize for ModcodSel {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            ModcodSel::Auto => s.serialize_str("auto"),
            ModcodSel::Fixed(m) => s.serialize_str(m.name()),
        }
    }
}

impl<'de> Deserialize<'de> for ModcodSel {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if s.eq_ignore_ascii_case("auto") {
            return Ok(ModcodSel::Auto);
        }
        match s.parse::<Modcod>() {
            Ok(m) if m.short() => Err(serde::de::Error::custom(format!("modcod '{s}': the frame size is the field \"short\""))),
            Ok(m) => Ok(ModcodSel::Fixed(m)),
            Err(e) => Err(serde::de::Error::custom(e)),
        }
    }
}

/// One DATV receive slot (REST `config` object).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RxConfig {
    pub offset_hz: f64,
    pub sym_rate: f64,
    pub modcod: ModcodSel,
    pub pilots: bool,
    /// Short FECFRAMEs (16200 bits, RX core 2.1; protocol 1.14); ignored
    /// with MODCOD auto (the scan follows the PLS decoder).
    pub short: bool,
    pub rolloff: f64,
    pub gold: u32,
    pub iterations: u32,
    pub ddc_gain: u32,
    pub scan: ScanCfg,
    /// Restarts on a suspected false lock of the frame sync (fixed MODCOD).
    pub watchdog: WatchdogCfg,
    pub auto_start: bool,
}

impl Default for RxConfig {
    fn default() -> Self {
        RxConfig {
            offset_hz: 0.0,
            sym_rate: 333e3,
            modcod: ModcodSel::Auto,
            pilots: false,
            short: false,
            rolloff: 0.35,
            gold: 0,
            iterations: 30,
            ddc_gain: 4,
            scan: ScanCfg::default(),
            watchdog: WatchdogCfg::default(),
            auto_start: false,
        }
    }
}

/// Fastest symbol rate of the PL timing loop (42 clocks / symbol at 100 MHz).
pub const SYM_RATE_MAX: f64 = 2.4e6;
/// The system ADC rate (plutosat-dsp's `AdcRate::System`).
pub const FS_SYSTEM: f64 = 12e6;

/// The ADC rate rule for plutosat-dsp's RX set-up.
pub fn adc_rule(adc_rate: f64) -> plutosat_dsp::dvbs2::rx::AdcRate {
    use plutosat_dsp::dvbs2::rx::AdcRate;
    if (adc_rate - FS_SYSTEM).abs() < 0.5 {
        AdcRate::System
    } else {
        AdcRate::Hz(adc_rate)
    }
}

/// Largest relative difference between a requested symbol rate and the
/// rate of the nearest integer decimation that is accepted (the timing loop
/// takes up the difference, as in M3: 333000 S/s runs as 333333).
pub const SYM_RATE_TOL: f64 = 0.005;

/// The exact rate fs / (2 d) of the nearest integer decimation d when the
/// requested rate is within [`SYM_RATE_TOL`] of it, else the rate itself
/// (plutosat-dsp then refuses it).
pub fn snap_sym_rate(sym_rate: f64, adc_rate: f64) -> f64 {
    let d = (adc_rate / (2.0 * sym_rate)).round().max(1.0);
    let exact = adc_rate / (2.0 * d);
    if ((exact - sym_rate) / sym_rate).abs() <= SYM_RATE_TOL {
        exact
    } else {
        sym_rate
    }
}

/// Lowest symbol rate the DDC supports at `adc_rate` (largest decimation
/// that `ddc_split` takes).
pub fn sym_rate_min(adc_rate: f64) -> f64 {
    let d = (1..=1024u32).rev().find(|&d| plutosat_dsp::dvbs2::rx::ddc_split(d).is_some()).unwrap_or(1);
    adc_rate / (2.0 * d as f64)
}

impl RxConfig {
    /// The fixed code (MODCOD and frame size); None with MODCOD auto.
    pub fn fixed_code(&self) -> Option<Modcod> {
        self.modcod.code(self.short)
    }

    /// The receiver parameters for a hypothesis (plutosat-dsp picks the
    /// decimation R x D).
    pub fn rx_params(&self, adc_rate: f64, modcod: Modcod, pilots: bool) -> plutosat_dsp::dvbs2::rx::RxParams {
        let exact = snap_sym_rate(self.sym_rate, adc_rate);
        plutosat_dsp::dvbs2::rx::RxParams {
            sym_rate: exact,
            // the signal's rate (a transmitter at 333000 S/s): the timing loop starts there
            requested_rate: (exact != self.sym_rate).then_some(self.sym_rate),
            adc_rate: adc_rule(adc_rate),
            decim: None,
            modcod,
            pilots,
            rolloff: self.rolloff,
            gold: self.gold,
            offset_hz: self.offset_hz,
            ddc_gain: self.ddc_gain,
            iterations: self.iterations,
            pls_grid: None,
        }
    }

    /// DDC set-up for this symbol rate: (R, D, exact symbol rate); what
    /// `RxParams::setup` accepts (an integer decimation within 100 ppm that
    /// the DDC supports, up to 1024).
    pub fn decimation(&self, adc_rate: f64) -> Result<(u32, u32, f64), String> {
        if !(self.sym_rate > 0.0 && self.sym_rate <= SYM_RATE_MAX) {
            return Err(format!("sym_rate {} outside 0 .. {SYM_RATE_MAX}", self.sym_rate));
        }
        let s = self.rx_params(adc_rate, Modcod::DEFAULT, false).setup().map_err(|e| format!("sym_rate {:.0}: {}", self.sym_rate, e.0))?;
        Ok((s.cic_r.max(1), s.fir_d, s.sym_rate))
    }

    pub fn validate(&self, adc_rate: f64) -> Result<(), String> {
        self.decimation(adc_rate)?;
        if self.offset_hz.abs() >= adc_rate / 2.0 {
            return Err(format!("offset_hz {} outside +-{}", self.offset_hz, adc_rate / 2.0));
        }
        if ![0.35, 0.25, 0.20].iter().any(|r| (r - self.rolloff).abs() < 1e-6) {
            return Err(format!("rolloff {} (0.35, 0.25, 0.20)", self.rolloff));
        }
        if self.gold >= plutosat_dsp::dvbs2::GOLD_CODES {
            return Err(format!("gold {} outside 0..{}", self.gold, plutosat_dsp::dvbs2::GOLD_CODES - 1));
        }
        if !(1..=63).contains(&self.iterations) {
            return Err(format!("iterations {} outside 1..63", self.iterations));
        }
        if self.ddc_gain > 8 {
            return Err(format!("ddc_gain {} outside 0..8", self.ddc_gain));
        }
        self.modcod.check_short(self.short)?;
        self.scan.validate()?;
        self.watchdog.validate()
    }
}

/// TS output to UDP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UdpCfg {
    pub enabled: bool,
    pub dest: String,
    pub ttl: u32,
    /// Multicast: local IPv4 address of the outgoing interface.
    pub interface: Option<String>,
    pub packets_per_datagram: usize,
}

impl Default for UdpCfg {
    fn default() -> Self {
        UdpCfg { enabled: false, dest: "239.255.10.1:1234".into(), ttl: 1, interface: None, packets_per_datagram: 7 }
    }
}

impl UdpCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=7).contains(&self.packets_per_datagram) {
            return Err("packets_per_datagram must be 1..7".into());
        }
        if self.ttl > 255 {
            return Err("ttl must be 0..255".into());
        }
        if let Some(i) = &self.interface {
            i.parse::<std::net::Ipv4Addr>().map_err(|_| format!("interface '{i}' is not an IPv4 address"))?;
        }
        if self.enabled {
            use std::net::ToSocketAddrs;
            self.dest.to_socket_addrs().map_err(|e| format!("dest '{}': {e}", self.dest))?;
        }
        Ok(())
    }
}

/// A `[rxN]` section: the slot config and its UDP output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct SlotCfg {
    #[serde(flatten)]
    pub rx: RxConfig,
    pub udp: UdpCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SpectrumCfg {
    /// Default display levels for every spectrum view; clients may override locally.
    pub display: DisplayLevels,
    pub source: String,
    pub fps: f64,
    /// Transform length of the wideband view: 512, 1024, 2048 or 4096 (FFT
    /// core >= 1.1; a 1.0 core does 4096 only).
    pub fft_len: u32,
    /// Read the results through the FFT's result DMA when the core (>= 1.1)
    /// and the device tree have it (file only; false: AXI-Lite).
    pub dma: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DisplayLevels {
    /// Channel mean above the frame noise floor, and the occupied-to-free margin (dB).
    pub occupancy_threshold_db: f64,
    pub occupancy_hysteresis_db: f64,
    pub auto: bool,
    pub min_db: f64,
    pub max_db: f64,
    pub wf_min_db: f64,
    pub wf_max_db: f64,
}

impl Default for DisplayLevels {
    fn default() -> Self {
        Self { occupancy_threshold_db: 3.0, occupancy_hysteresis_db: 2.0, auto: true, min_db: -110.0, max_db: -40.0, wf_min_db: -103.0, wf_max_db: -48.0 }
    }
}

impl DisplayLevels {
    pub fn validate(&self) -> Result<(), String> {
        for (name, value, max) in [("occupancy_threshold_db", self.occupancy_threshold_db, 60.0),
            ("occupancy_hysteresis_db", self.occupancy_hysteresis_db, 30.0)] {
            if !value.is_finite() || !(0.0..=max).contains(&value) {
                return Err(format!("{name} must be finite and within 0..{max} dB"));
            }
        }
        for (lo, hi) in [(self.min_db, self.max_db), (self.wf_min_db, self.wf_max_db)] {
            if !lo.is_finite() || !hi.is_finite() || lo < -200.0 || hi > 40.0 || hi - lo < 1.0 {
                return Err("display levels require -200 <= min < max <= 40 dBFS and at least 1 dB range".into());
            }
        }
        Ok(())
    }
}

impl Default for SpectrumCfg {
    fn default() -> Self {
        SpectrumCfg { display: DisplayLevels::default(), source: "rx0".into(), fps: 30.0, fft_len: 4096, dma: true }
    }
}

/// Transform lengths of the PL FFT (core >= 1.1).
pub const FFT_LENS: [u32; 4] = [512, 1024, 2048, 4096];

fn check_fft_len(n: u32) -> Result<(), String> {
    if !FFT_LENS.contains(&n) {
        return Err(format!("fft_len {n}: 512, 1024, 2048 or 4096"));
    }
    Ok(())
}

impl SpectrumCfg {
    pub fn validate(&self) -> Result<(), String> {
        self.display.validate()?;
        if self.source != "rx0" {
            return Err(format!("spectrum source '{}' (only rx0 for now)", self.source));
        }
        if !(1.0..=60.0).contains(&self.fps) {
            return Err(format!("fps {} outside 1..60", self.fps));
        }
        check_fft_len(self.fft_len)
    }
}

/// Narrowband receive (nbiq channels, the overview, the users' sessions).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NbCfg {
    /// false: no narrowband receive (the nbiq core is left alone).
    pub enabled: bool,
    /// AD9363 channel of the narrowband polarisation: "rx0" or "rx1".
    pub source: String,
    /// Centre of the 600 kHz overview (IF Hz).
    pub centre_hz: f64,
    /// Target frame rate of the overview waterfall.
    pub fps: f64,
    /// Transform length of the overview (512..4096, see SpectrumCfg::fft_len).
    pub fft_len: u32,
    /// Frame rate of a user's zoom (4096 points of the 48 kHz channel,
    /// computed on the ARM; above 11.7 the frames overlap).
    pub zoom_fps: f64,
    /// nbiq channels given out to the users' sessions and the background
    /// tasks (FT8, recorder, beacon lock), 1..7: the first of channels
    /// 0..3, 5..7 (an nbiq 2.0 core has 0..3 only).
    pub user_channels: usize,
    /// Audio per message, ms (20..40 recommended).
    pub audio_block_ms: f64,
    /// Queued audio per client beyond which the oldest is dropped.
    pub audio_max_ms: f64,
    /// Signal meter messages per second.
    pub meter_hz: f64,
    /// Fine tuning range around the nbiq channel centre before the channel
    /// is re-centred, Hz.
    pub recentre_hz: f64,
    /// Keep the core this long after the last user left.
    pub linger_s: f64,
    /// S-meter calibration of the station (dB added to the passband level
    /// in dBFS to get dBm at the antenna, for the front end's S units).
    pub smeter_cal_db: f64,
}

impl Default for NbCfg {
    fn default() -> Self {
        NbCfg {
            enabled: true,
            source: "rx1".into(),
            centre_hz: 739.75e6,
            fps: 30.0,
            fft_len: 4096,
            zoom_fps: 11.7,
            user_channels: 7,
            audio_block_ms: 30.0,
            audio_max_ms: 200.0,
            meter_hz: 10.0,
            recentre_hz: 12e3,
            linger_s: 3.0,
            smeter_cal_db: -24.0,
        }
    }
}

impl NbCfg {
    pub fn src(&self) -> u32 {
        (self.source == "rx1") as u32
    }

    /// Whether the overview fits the receiver's band at this LO.
    pub fn check_centre(&self, radio: &RadioCfg) -> Result<(), String> {
        let lim = radio.adc_rate_hz / 2.0 - 300e3;
        if (self.centre_hz - radio.rx_lo_hz).abs() > lim {
            return Err(format!(
                "the overview centre {:.0} is {:+.0} Hz from the RX LO {:.0}: it must lie within +-{lim:.0}",
                self.centre_hz,
                self.centre_hz - radio.rx_lo_hz,
                radio.rx_lo_hz
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if !["rx0", "rx1"].contains(&self.source.as_str()) {
            return Err(format!("source '{}' (rx0 or rx1)", self.source));
        }
        if !(1e6..=6e9).contains(&self.centre_hz) {
            return Err(format!("centre_hz {} outside 1 MHz .. 6 GHz", self.centre_hz));
        }
        if !(1.0..=60.0).contains(&self.fps) {
            return Err(format!("fps {} outside 1..60", self.fps));
        }
        if !(0.5..=23.5).contains(&self.zoom_fps) {
            return Err(format!("zoom_fps {} outside 0.5..23.5", self.zoom_fps));
        }
        check_fft_len(self.fft_len)?;
        if !(1..=crate::nb::hw::USER_CHANNELS).contains(&self.user_channels) {
            return Err(format!("user_channels {} outside 1..{}", self.user_channels, crate::nb::hw::USER_CHANNELS));
        }
        if !(10.0..=100.0).contains(&self.audio_block_ms) {
            return Err(format!("audio_block_ms {} outside 10..100", self.audio_block_ms));
        }
        if !(50.0..=5000.0).contains(&self.audio_max_ms) {
            return Err(format!("audio_max_ms {} outside 50..5000", self.audio_max_ms));
        }
        if !(1.0..=25.0).contains(&self.meter_hz) {
            return Err(format!("meter_hz {} outside 1..25", self.meter_hz));
        }
        if !(-200.0..=200.0).contains(&self.smeter_cal_db) {
            return Err(format!("smeter_cal_db {} outside -200 .. 200", self.smeter_cal_db));
        }
        if !(2e3..=15e3).contains(&self.recentre_hz) {
            return Err(format!("recentre_hz {} outside 2000..15000", self.recentre_hz));
        }
        Ok(())
    }
}

/// The background FT8 / FT4 decoder (`[ft8]`, `PUT /api/ft8`; api.md 6.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ft8Cfg {
    /// Run the decoder.
    pub enabled: bool,
    /// "FT8" or "FT4".
    pub mode: String,
    /// "channel": a narrowband channel of its own (one of the user
    /// channels, `nb.user_channels`); "session": the audio of a user's session tuned to
    /// `freq_hz` in USB (no channel taken; idle while there is none).
    pub source: String,
    /// USB dial frequency, IF Hz (downlink = + radio.lnb_lo_hz).
    pub freq_hz: f64,
    /// Channel source: SSB filter (2400, 2700, 3000) and AGC preset.
    pub filter_hz: f64,
    pub agc: String,
    /// Decoder passes (1 = no signal subtraction; each pass costs about
    /// 0.5 .. 1.5 s of an A9 core on a busy slot).
    pub passes: usize,
    /// Candidates per pass (0 = the mode's default, 300 FT8 / 200 FT4).
    pub max_candidates: usize,
    /// Audio range searched, Hz.
    pub freq_min_hz: f64,
    pub freq_max_hz: f64,
    /// Decodes kept for `GET /api/ft8/decodes`.
    pub history: usize,
    /// Nice value of the decoder thread (0..19): the receive threads come first.
    pub nice: i32,
}

impl Default for Ft8Cfg {
    fn default() -> Self {
        Ft8Cfg {
            enabled: false,
            mode: "FT8".into(),
            source: "channel".into(),
            freq_hz: 739.544e6,
            filter_hz: 3000.0,
            agc: "slow".into(),
            passes: 2,
            max_candidates: 0,
            freq_min_hz: 100.0,
            freq_max_hz: 3100.0,
            history: 1000,
            nice: 10,
        }
    }
}

impl Ft8Cfg {
    /// Validate and normalise (mode in capitals, source in lower case).
    pub fn validate(&self) -> Result<(), String> {
        if !["FT8", "FT4"].contains(&self.mode.as_str()) {
            return Err(format!("mode '{}' (FT8 or FT4)", self.mode));
        }
        if !["channel", "session"].contains(&self.source.as_str()) {
            return Err(format!("source '{}' (channel or session)", self.source));
        }
        if !(1e6..=6e9).contains(&self.freq_hz) {
            return Err(format!("freq_hz {} outside 1 MHz .. 6 GHz", self.freq_hz));
        }
        if !crate::nb::session::SSB_FILTERS.contains(&self.filter_hz) {
            return Err(format!("filter_hz {} ({:?})", self.filter_hz, crate::nb::session::SSB_FILTERS));
        }
        if !crate::nb::session::AGC_PRESETS.contains(&self.agc.as_str()) {
            return Err(format!("agc '{}' (fast, medium, slow, off)", self.agc));
        }
        if !(1..=3).contains(&self.passes) {
            return Err(format!("passes {} outside 1..3", self.passes));
        }
        if self.max_candidates > 1000 {
            return Err(format!("max_candidates {} above 1000", self.max_candidates));
        }
        if !(0.0..=4000.0).contains(&self.freq_min_hz) || !(self.freq_min_hz + 100.0..=4000.0).contains(&self.freq_max_hz) {
            return Err(format!("freq_min_hz / freq_max_hz {} / {} (0 .. 4000, min + 100 <= max)", self.freq_min_hz, self.freq_max_hz));
        }
        if !(1..=100_000).contains(&self.history) {
            return Err(format!("history {} outside 1..100000", self.history));
        }
        if !(0..=19).contains(&self.nice) {
            return Err(format!("nice {} outside 0..19", self.nice));
        }
        Ok(())
    }

    /// The same with `mode` / `source` case-normalised.
    pub fn normalised(mut self) -> Ft8Cfg {
        self.mode = self.mode.to_ascii_uppercase();
        self.source = self.source.to_ascii_lowercase();
        self
    }

    pub fn ft8_mode(&self) -> plutosat_ft8::Mode {
        if self.mode == "FT4" {
            plutosat_ft8::Mode::Ft4
        } else {
            plutosat_ft8::Mode::Ft8
        }
    }
}

/// The background narrowband recorder (`[recorder]`, `PUT /api/recorder`;
/// api.md 6.6): the store and its channels.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecorderCfg {
    /// Directory of the recordings (one directory per over).
    pub dir: String,
    /// Storage limit, MB (10^6 bytes): the oldest overs are deleted first.
    pub max_mb: f64,
    /// Overs older than this are deleted, days (0 = no age limit).
    pub retention_days: f64,
    /// Nice value of the post-processing thread (RADE decoding; 0..19).
    pub nice: i32,
    /// Post-process (decode) new overs automatically.
    pub decode: bool,
    /// The recorder channels: each takes a narrowband channel of its own
    /// while enabled.
    pub channels: Vec<RecChannelCfg>,
}

impl Default for RecorderCfg {
    fn default() -> Self {
        RecorderCfg {
            dir: "/var/lib/plutosat/recordings".into(),
            max_mb: 2000.0,
            retention_days: 30.0,
            nice: 19,
            decode: true,
            channels: vec![RecChannelCfg::default()],
        }
    }
}

/// Recorder modes.
pub const REC_MODES: [&str; 4] = ["rade", "usb", "lsb", "cw"];

/// One recorder channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecChannelCfg {
    /// Name: 1..16 of a-z 0-9 - _ (unique).
    pub id: String,
    pub enabled: bool,
    /// "rade" (FreeDV RADE V1 in USB: recorded while in sync), "usb",
    /// "lsb", "cw" (recorded while the signal is above the noise floor).
    pub mode: String,
    /// Dial frequency (USB / LSB carrier, CW: the carrier heard at the
    /// pitch), IF Hz (downlink = + radio.lnb_lo_hz).
    pub freq_hz: f64,
    /// Receive filter: SSB 2400 | 2700 | 3000, CW 200 | 500; 0 = the
    /// mode's default (RADE 3000, SSB 2700, CW 500).
    pub filter_hz: f64,
    /// AGC preset of the channel ("fast", "medium", "slow", "off").
    pub agc: String,
    pub cw_pitch_hz: f64,
    /// Audio kept from before the start of a signal, s (0 .. 3).
    pub pre_roll_s: f64,
    /// Audio kept after its end, s (0 .. 10).
    pub post_roll_s: f64,
    /// Power gate (SSB, CW): the signal must be this far above the noise
    /// floor to open the gate, dB ...
    pub open_db: f64,
    /// ... and counts as present while this far above it.
    pub close_db: f64,
    /// ... and the gate closes after this long without it, s (CW: the
    /// gaps between words).
    pub hang_s: f64,
    /// Overs with less signal than this are not kept, s.
    pub min_s: f64,
    /// Longer overs are split, s.
    pub max_s: f64,
}

impl Default for RecChannelCfg {
    fn default() -> Self {
        RecChannelCfg {
            id: "rade".into(),
            enabled: false,
            mode: "rade".into(),
            freq_hz: 739.640e6,
            filter_hz: 0.0,
            agc: "slow".into(),
            cw_pitch_hz: 700.0,
            pre_roll_s: 2.0,
            post_roll_s: 1.5,
            open_db: 8.0,
            close_db: 4.0,
            hang_s: 0.0,
            min_s: 1.0,
            max_s: 600.0,
        }
    }
}

impl RecChannelCfg {
    /// The filter in use (0: the mode's default).
    pub fn filter(&self) -> f64 {
        match (self.filter_hz, self.mode.as_str()) {
            (f, _) if f > 0.0 => f,
            (_, "rade") => 3000.0,
            (_, m) => crate::nb::session::SessionCfg::default_filter(m),
        }
    }

    /// The power gate's hang time in use (0: the mode's default, SSB 3 s, CW 5 s).
    pub fn hang(&self) -> f64 {
        match (self.hang_s, self.mode.as_str()) {
            (h, _) if h > 0.0 => h,
            (_, "cw") => 5.0,
            _ => 3.0,
        }
    }

    /// The demodulator settings of its channel.
    pub fn session(&self) -> crate::nb::session::SessionCfg {
        crate::nb::session::SessionCfg {
            freq_hz: self.freq_hz,
            mode: if self.mode == "rade" { "usb".into() } else { self.mode.clone() },
            filter_hz: self.filter(),
            agc: self.agc.clone(),
            cw_pitch_hz: self.cw_pitch_hz,
            name: format!("rec {}", self.id).chars().take(16).collect(),
            ..Default::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id_ok = (1..=16).contains(&self.id.len()) && self.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !id_ok {
            return Err(format!("id '{}' (1..16 of a-z 0-9 - _)", self.id));
        }
        if !REC_MODES.contains(&self.mode.as_str()) {
            return Err(format!("{}: mode '{}' ({REC_MODES:?})", self.id, self.mode));
        }
        if !(1e6..=6e9).contains(&self.freq_hz) {
            return Err(format!("{}: freq_hz {} outside 1 MHz .. 6 GHz", self.id, self.freq_hz));
        }
        let sm = if self.mode == "rade" { "usb" } else { self.mode.as_str() };
        if self.filter_hz != 0.0 && !crate::nb::session::SessionCfg::filters(sm).contains(&self.filter_hz) {
            return Err(format!("{}: filter_hz {} ({:?} or 0)", self.id, self.filter_hz, crate::nb::session::SessionCfg::filters(sm)));
        }
        if self.mode == "rade" && self.filter_hz != 0.0 && self.filter_hz < 2700.0 {
            return Err(format!("{}: RADE needs filter_hz 2700 or 3000 (it occupies 750 .. 2250 Hz)", self.id));
        }
        if !crate::nb::session::AGC_PRESETS.contains(&self.agc.as_str()) {
            return Err(format!("{}: agc '{}' (fast, medium, slow, off)", self.id, self.agc));
        }
        if !(300.0..=1200.0).contains(&self.cw_pitch_hz) {
            return Err(format!("{}: cw_pitch_hz {} outside 300 .. 1200", self.id, self.cw_pitch_hz));
        }
        if !(0.0..=3.0).contains(&self.pre_roll_s) || !(0.0..=10.0).contains(&self.post_roll_s) {
            return Err(format!("{}: pre_roll_s / post_roll_s {} / {} (0 .. 3 / 0 .. 10)", self.id, self.pre_roll_s, self.post_roll_s));
        }
        if !(1.0..=40.0).contains(&self.open_db) || !(0.0..=self.open_db).contains(&self.close_db) {
            return Err(format!("{}: open_db / close_db {} / {} (1 .. 40, 0 .. open_db)", self.id, self.open_db, self.close_db));
        }
        if !(0.0..=60.0).contains(&self.hang_s) {
            return Err(format!("{}: hang_s {} outside 0 .. 60", self.id, self.hang_s));
        }
        if !(0.0..=60.0).contains(&self.min_s) || !(10.0..=3600.0).contains(&self.max_s) {
            return Err(format!("{}: min_s / max_s {} / {} (0 .. 60 / 10 .. 3600)", self.id, self.min_s, self.max_s));
        }
        Ok(())
    }
}

impl RecorderCfg {
    /// The same with mode / AGC names in lower case.
    pub fn normalised(mut self) -> RecorderCfg {
        for c in self.channels.iter_mut() {
            c.mode = c.mode.to_ascii_lowercase();
            c.agc = c.agc.to_ascii_lowercase();
        }
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.dir.trim().is_empty() {
            return Err("dir is empty".into());
        }
        if !(1.0..=1e7).contains(&self.max_mb) {
            return Err(format!("max_mb {} outside 1 .. 10^7", self.max_mb));
        }
        if !(0.0..=36500.0).contains(&self.retention_days) {
            return Err(format!("retention_days {} outside 0 .. 36500", self.retention_days));
        }
        if !(0..=19).contains(&self.nice) {
            return Err(format!("nice {} outside 0..19", self.nice));
        }
        if self.channels.len() > 8 {
            return Err(format!("{} channels (at most 8)", self.channels.len()));
        }
        for (i, c) in self.channels.iter().enumerate() {
            c.validate()?;
            if self.channels[..i].iter().any(|o| o.id == c.id) {
                return Err(format!("channel id '{}' twice", c.id));
            }
        }
        Ok(())
    }
}

/// The standard QO-100 DATV symbol rates (the front end's list, integer
/// kS/s as sent): each runs at the nearest rate the TX split supports
/// (`tx_sym_rate`).
pub const TX_SYM_RATES: [f64; 9] = [33000.0, 66000.0, 125000.0, 250000.0, 333000.0, 500000.0, 1000000.0, 1500000.0, 2000000.0];
/// TX symbol rates accepted (the exact rate): 33.33 k (32967 for 33000) .. 2 M.
pub const TX_SYM_RATE_MIN: f64 = 32_000.0;
pub const TX_SYM_RATE_MAX: f64 = 2_000_000.0;
/// AD9363 TX attenuation range, dB.
pub const TX_ATTEN_MAX: f64 = 89.75;

/// The samples per symbol and exact rate a requested TX symbol rate runs
/// at: the nearest samples per symbol at `fs` that the TX split (RRC x CIC)
/// supports, within 0.5 % (the RX rule), else the next nearest (333000 ->
/// 36 = 333333.3 S/s, 66000 -> 182 = 65934.1, 33000 -> 364 = 32967.0).
pub fn tx_sym_rate(sym_rate: f64, fs: f64) -> Result<(u32, f64), String> {
    let sps = plutosat_dsp::dvbs2::tx::snap_sps(sym_rate, fs, SYM_RATE_TOL)
        .ok_or_else(|| format!("sym_rate {sym_rate:.0}: no samples per symbol at {fs:.0} S/s within 0.5 % that the transmitter supports"))?;
    let exact = fs / sps as f64;
    if !(TX_SYM_RATE_MIN..=TX_SYM_RATE_MAX + 0.5).contains(&exact) {
        return Err(format!("sym_rate {sym_rate:.0} outside {TX_SYM_RATE_MIN:.0} .. {TX_SYM_RATE_MAX:.0}"));
    }
    Ok((sps, exact))
}

/// The DATV transmit slot's settings (REST `config` object of
/// `/api/tx/0`; api.md section 7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TxConfig {
    /// Carrier centre frequency (uplink, RF), Hz.
    pub freq_hz: f64,
    /// Digital frequency offset of the core's NCO, Hz: the TX LO is
    /// `freq_hz - offset_hz` (keeps the LO leakage away from the carrier).
    pub offset_hz: f64,
    /// Requested symbol rate (one of [`TX_SYM_RATES`] normally); runs at
    /// the nearest supported rate ([`tx_sym_rate`]).
    pub sym_rate: f64,
    pub modcod: ModcodSel,
    pub pilots: bool,
    /// Short FECFRAMEs (16200 bits, TX core 1.2; protocol 1.14).
    pub short: bool,
    pub rolloff: f64,
    pub gold: u32,
    /// AD9363 TX attenuation while on air, dB (0 .. 89.75).
    pub atten_db: f64,
    /// Carrier only: an unmodulated test tone at the carrier frequency
    /// (CTRL CARRIER_ONLY; needs a non-zero offset).
    pub carrier_only: bool,
    /// Station callsign: SDT service name and provider.
    pub callsign: String,
    /// Codecs the browser should encode (the plan's recommendation; the
    /// uplink's `tx.stream` declares what it sends).
    pub video_codec: String,
    pub audio_codec: String,
    /// Audio bit rate, bit/s (0: the plan's recommendation).
    pub audio_bps: f64,
    /// Decoder delay: DTS = capture time + delay (raised to what the frame
    /// duration needs at low rates).
    pub mux_delay_ms: f64,
    /// How the key-frame budget (the air time of the largest access unit
    /// the delay covers) is chosen: "auto" (measured from the uplink's key
    /// and other frames, applied when a transmission starts) or "manual"
    /// (`keyframe_ms`). api.md 7.4.
    pub keyframe_mode: String,
    /// auto: the budget before the first measurement, in average frames at
    /// the target video rate (0: by codec, 14 for H.264 / H.265, 5 for AV1).
    pub keyframe_frames: f64,
    /// manual: the key-frame budget, ms of air time (0: not covered).
    pub keyframe_ms: f64,
    /// Bound of the mux queue (in channel time) beyond which video is
    /// dropped up to the next key frame.
    pub queue_max_ms: f64,
    /// BBFRAMEs queued ahead of the one on air, in air time (at least 2).
    pub inflight_ms: f64,
    /// Safety margin of the target video bit rate.
    pub rate_margin: f64,
    /// Hard limit of one transmission (on air), s.
    pub timeout_s: f64,
    /// TX stops when the controlling client sent no heartbeat for this long.
    pub heartbeat_s: f64,
    /// Output power calibration (none: the status shows the level relative
    /// to full scale only, no dBm). api.md 7.8.
    pub power_cal: Option<PowerCal>,
}

/// The TX output power calibration: the output (dBm, at the point where it
/// was measured) of a 0 dBFS signal at 0 dB attenuation. The estimate is
/// that + the core's digital level (dBFS) - the attenuation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct PowerCal {
    /// One value for every frequency.
    pub dbm_0dbfs: Option<f64>,
    /// Or per frequency: [[freq_hz, dbm_0dbfs], ...], ascending, linear
    /// interpolation, the end values beyond (takes precedence).
    pub points: Vec<[f64; 2]>,
    /// Where and how it was measured (shown with the estimate).
    pub note: String,
}

impl PowerCal {
    /// dBm of a 0 dBFS signal at 0 dB attenuation at `freq_hz`.
    pub fn dbm_0dbfs_at(&self, freq_hz: f64) -> Option<f64> {
        let p = &self.points;
        if p.is_empty() {
            return self.dbm_0dbfs;
        }
        if freq_hz <= p[0][0] {
            return Some(p[0][1]);
        }
        for w in p.windows(2) {
            if freq_hz <= w[1][0] {
                let t = (freq_hz - w[0][0]) / (w[1][0] - w[0][0]);
                return Some(w[0][1] + t * (w[1][1] - w[0][1]));
            }
        }
        Some(p[p.len() - 1][1])
    }

    pub fn validate(&self) -> Result<(), String> {
        let ok = |v: f64| v.is_finite() && (-60.0..=70.0).contains(&v);
        if self.dbm_0dbfs.is_none() && self.points.is_empty() {
            return Err("power_cal: dbm_0dbfs or points".into());
        }
        if self.dbm_0dbfs.is_some_and(|v| !ok(v)) {
            return Err(format!("power_cal.dbm_0dbfs {} outside -60 .. 70", self.dbm_0dbfs.unwrap()));
        }
        for (i, q) in self.points.iter().enumerate() {
            if !(q[0].is_finite() && (70e6..=6e9).contains(&q[0]) && ok(q[1])) {
                return Err(format!("power_cal.points[{i}] {q:?}: [70e6 .. 6e9 Hz, -60 .. 70 dBm]"));
            }
            if i > 0 && q[0] <= self.points[i - 1][0] {
                return Err("power_cal.points: frequencies must ascend".into());
            }
        }
        if self.note.len() > 200 {
            return Err("power_cal.note: at most 200 characters".into());
        }
        Ok(())
    }
}

impl Default for TxConfig {
    fn default() -> Self {
        TxConfig {
            freq_hz: 2_405_500_000.0,
            offset_hz: 1_000_000.0,
            sym_rate: 333_000.0,
            modcod: ModcodSel::Fixed(Modcod::from_index(5).unwrap()),
            pilots: false,
            short: false,
            rolloff: 0.35,
            gold: 0,
            atten_db: 30.0,
            carrier_only: false,
            callsign: "N0CALL".into(),
            video_codec: "h265".into(),
            audio_codec: "opus".into(),
            audio_bps: 0.0,
            mux_delay_ms: 200.0,
            keyframe_mode: "auto".into(),
            keyframe_frames: 0.0,
            keyframe_ms: crate::tx::plan::KEYFRAME_MS,
            queue_max_ms: crate::tx::plan::QUEUE_MAX_MS,
            inflight_ms: 50.0,
            rate_margin: 0.05,
            timeout_s: 900.0,
            heartbeat_s: 3.0,
            power_cal: None,
        }
    }
}

/// Occupied bandwidth (1 + roll-off) x symbol rate.
pub fn occupied_bw(sym_rate: f64, rolloff: f64) -> f64 {
    (1.0 + rolloff) * sym_rate
}

impl TxConfig {
    /// The code transmitted: the MODCOD with the frame size (`validate`
    /// refuses short 9/10; the normal frame then).
    pub fn modcod(&self) -> Modcod {
        match self.modcod {
            ModcodSel::Fixed(m) => m.with_short(self.short).unwrap_or(m),
            ModcodSel::Auto => Modcod::from_index(5).unwrap(),
        }
    }

    pub fn tx_lo_hz(&self) -> f64 {
        self.freq_hz - self.offset_hz
    }

    pub fn validate(&self, fs: f64, band: (f64, f64)) -> Result<(), String> {
        if self.modcod == ModcodSel::Auto {
            return Err("modcod: the transmitter needs a fixed MODCOD".into());
        }
        self.modcod.check_short(self.short)?;
        let (_, sr) = tx_sym_rate(self.sym_rate, fs)?;
        if ![0.35, 0.25, 0.20].iter().any(|r| (r - self.rolloff).abs() < 1e-6) {
            return Err(format!("rolloff {} (0.35, 0.25, 0.20)", self.rolloff));
        }
        if self.gold >= plutosat_dsp::dvbs2::GOLD_CODES {
            return Err(format!("gold {} outside 0..{}", self.gold, plutosat_dsp::dvbs2::GOLD_CODES - 1));
        }
        let half = occupied_bw(sr, self.rolloff) / 2.0;
        if self.freq_hz - half < band.0 - 0.5 || self.freq_hz + half > band.1 + 0.5 {
            return Err(format!(
                "freq_hz {:.0}: the signal ({:.0} Hz wide) must lie within the uplink band {:.0} .. {:.0}",
                self.freq_hz,
                2.0 * half,
                band.0,
                band.1
            ));
        }
        if self.offset_hz.abs() + half > fs / 2.0 * 0.9 {
            return Err(format!("offset_hz {:.0}: the signal must lie within +-{:.0} Hz of the TX LO", self.offset_hz, fs / 2.0 * 0.9));
        }
        if self.carrier_only && self.offset_hz == 0.0 {
            return Err("carrier_only needs a non-zero offset_hz (the tone is the NCO)".into());
        }
        if !(325e6..=3.8e9).contains(&self.tx_lo_hz()) {
            return Err(format!("TX LO {:.0} outside 325 MHz .. 3.8 GHz", self.tx_lo_hz()));
        }
        if !(0.0..=TX_ATTEN_MAX).contains(&self.atten_db) {
            return Err(format!("atten_db {} outside 0 .. {TX_ATTEN_MAX}", self.atten_db));
        }
        let cs = self.callsign.trim();
        if cs.is_empty() || cs.len() > 32 || !cs.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
            return Err(format!("callsign '{}': 1..32 printable ASCII characters", self.callsign));
        }
        if !["h264", "h265", "av1"].contains(&self.video_codec.as_str()) {
            return Err(format!("video_codec '{}' (h264, h265, av1)", self.video_codec));
        }
        if !["opus", "aac"].contains(&self.audio_codec.as_str()) {
            return Err(format!("audio_codec '{}' (opus, aac)", self.audio_codec));
        }
        if !(self.audio_bps == 0.0 || (6000.0..=256000.0).contains(&self.audio_bps)) {
            return Err(format!("audio_bps {} (0 = recommended, or 6000 .. 256000)", self.audio_bps));
        }
        for (name, v, lo, hi) in [
            ("mux_delay_ms", self.mux_delay_ms, 50.0, 10000.0),
            ("keyframe_frames", self.keyframe_frames, 0.0, 30.0),
            ("keyframe_ms", self.keyframe_ms, 0.0, 5000.0),
            ("queue_max_ms", self.queue_max_ms, 50.0, 5000.0),
            ("inflight_ms", self.inflight_ms, 10.0, 1000.0),
            ("rate_margin", self.rate_margin, 0.0, 0.5),
            ("timeout_s", self.timeout_s, 10.0, 7200.0),
            ("heartbeat_s", self.heartbeat_s, 1.0, 30.0),
        ] {
            if !(lo..=hi).contains(&v) {
                return Err(format!("{name} {v} outside {lo} .. {hi}"));
            }
        }
        if !["auto", "manual"].contains(&self.keyframe_mode.as_str()) {
            return Err(format!("keyframe_mode '{}' (auto, manual)", self.keyframe_mode));
        }
        if let Some(p) = &self.power_cal {
            p.validate()?;
        }
        Ok(())
    }
}

/// The `[tx]` section: the slot settings and the limits only the config
/// file sets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TxCfg {
    /// false: no transmit slot (the core is left alone).
    pub enabled: bool,
    #[serde(flatten)]
    pub tx: TxConfig,
    /// The uplink band the signal must lie in (default: QO-100 wideband
    /// uplink 2401.5 .. 2409.5 MHz).
    pub band_min_hz: f64,
    pub band_max_hz: f64,
    /// Attenuation while not on air (armed / off), dB.
    pub idle_atten_db: f64,
    /// Armed without going on air for this long: off.
    pub arm_timeout_s: f64,
}

impl Default for TxCfg {
    fn default() -> Self {
        TxCfg { enabled: true, tx: TxConfig::default(), band_min_hz: 2_401_500_000.0, band_max_hz: 2_409_500_000.0, idle_atten_db: TX_ATTEN_MAX, arm_timeout_s: 120.0 }
    }
}

impl TxCfg {
    pub fn band(&self) -> (f64, f64) {
        (self.band_min_hz, self.band_max_hz)
    }

    pub fn validate(&self, fs: f64) -> Result<(), String> {
        if !(self.band_min_hz < self.band_max_hz && self.band_min_hz >= 70e6 && self.band_max_hz <= 6e9) {
            return Err(format!("band {} .. {}", self.band_min_hz, self.band_max_hz));
        }
        if !(0.0..=TX_ATTEN_MAX).contains(&self.idle_atten_db) {
            return Err(format!("idle_atten_db {}", self.idle_atten_db));
        }
        if !(5.0..=3600.0).contains(&self.arm_timeout_s) {
            return Err(format!("arm_timeout_s {} outside 5 .. 3600", self.arm_timeout_s));
        }
        self.tx.validate(fs, self.band())
    }
}

/// Per-client WebSocket queue limits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WsCfg {
    pub video_max_bytes: usize,
    pub video_max_ms: f64,
    pub audio_max_bytes: usize,
    pub audio_max_ms: f64,
    pub control_max: usize,
    pub stall_s: f64,
}

impl Default for WsCfg {
    fn default() -> Self {
        WsCfg {
            video_max_bytes: 1_500_000,
            video_max_ms: 1500.0,
            audio_max_bytes: 512_000,
            audio_max_ms: 2000.0,
            control_max: 256,
            stall_s: 30.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HwCfg {
    /// "board" or "sim".
    pub mode: String,
    /// sim: TS file played through the simulated receiver ("" = generated test stream).
    pub sim_ts: String,
    /// sim: the simulated DATV signal (MODCOD, " short" after it for short
    /// FECFRAMEs, e.g. "8psk2/3 short").
    pub sim_modcod: String,
    pub sim_pilots: bool,
    pub sim_sym_rate: f64,
    pub sim_offset_hz: f64,
    pub sim_esn0_db: f64,
    /// sim: a second DATV signal on the air (for rx1).
    pub sim2_enabled: bool,
    pub sim2_modcod: String,
    pub sim2_pilots: bool,
    pub sim2_sym_rate: f64,
    pub sim2_offset_hz: f64,
    pub sim2_esn0_db: f64,
    /// sim: the RX core's version, "2.1" (two receive slots, 8PSK and short
    /// frames), "2.0" (two receive slots) or "1.4" (slot 0 only).
    pub sim_rx_core: String,
    /// sim: the TX core's version, "1.2" (8PSK and short frames) or "1.1".
    pub sim_tx_core: String,
    /// sim: the nbiq core's version, "2.1" (eight channels) or "2.0" (five
    /// channels, the ring address rule RING_BASE | offset).
    pub sim_nbiq_core: String,
    /// sim: the FFT core's version, "1.1" (512..4096 points) or "1.0"
    /// (4096 only).
    pub sim_fft: String,
    /// sim: narrowband transmit loops into the simulated narrowband
    /// receiver; TX full scale at 0 dB attenuation arrives at -this dBFS.
    pub sim_nbtx_loss_db: f64,
    /// sim: the LNB's frequency error: every downlink signal is received
    /// this far from its frequency (Hz at the start), drifting by
    /// `sim_lnb_drift_hz_s` plus a random walk of `sim_lnb_walk_hz` RMS
    /// per square root of a second (the beacon lock, api.md 6.7).
    pub sim_lnb_offset_hz: f64,
    pub sim_lnb_drift_hz_s: f64,
    pub sim_lnb_walk_hz: f64,
    /// sim: a RADE V1 station on the narrowband band: this speech (16 kHz
    /// mono WAV) encoded and sent in USB at `sim_rade_downlink_hz` (dial),
    /// `sim_rade_level_dbfs`, every `sim_rade_period_s` (the over, then
    /// silence). "" = none.
    pub sim_rade_speech: String,
    pub sim_rade_downlink_hz: f64,
    pub sim_rade_level_dbfs: f64,
    pub sim_rade_period_s: f64,
}

impl HwCfg {
    pub fn validate(&self) -> Result<(), String> {
        if self.sim_lnb_offset_hz.abs() > 100e3 || self.sim_lnb_drift_hz_s.abs() > 100.0 || !(0.0..=100.0).contains(&self.sim_lnb_walk_hz) {
            return Err("sim_lnb_offset_hz (+-100 kHz), sim_lnb_drift_hz_s (+-100 Hz/s), sim_lnb_walk_hz (0..100)".into());
        }
        Ok(())
    }
}

impl Default for HwCfg {
    fn default() -> Self {
        HwCfg {
            mode: "board".into(),
            sim_ts: String::new(),
            sim_modcod: "qpsk2/3".into(),
            sim_pilots: false,
            sim_sym_rate: 333e3,
            sim_offset_hz: 0.0,
            sim_esn0_db: 8.0,
            sim2_enabled: true,
            sim2_modcod: "qpsk3/4".into(),
            sim2_pilots: true,
            sim2_sym_rate: 333e3,
            sim2_offset_hz: 1.25e6,
            sim2_esn0_db: 7.0,
            sim_rx_core: "2.1".into(),
            sim_tx_core: "1.2".into(),
            sim_nbiq_core: "2.1".into(),
            sim_fft: "1.1".into(),
            sim_nbtx_loss_db: 30.0,
            sim_lnb_offset_hz: 0.0,
            sim_lnb_drift_hz_s: 0.0,
            sim_lnb_walk_hz: 0.0,
            sim_rade_speech: String::new(),
            sim_rade_downlink_hz: 10_489.640e6,
            sim_rade_level_dbfs: -86.0,
            sim_rade_period_s: 20.0,
        }
    }
}

/// Merge a JSON patch object into a JSON value (objects recursively,
/// everything else replaced): used for partial PUTs.
pub fn merge_json(base: &mut serde_json::Value, patch: &serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(bv) if bv.is_object() && v.is_object() => merge_json(bv, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// `base` with the fields of `patch` replaced (partial update).
pub fn patched<T: Serialize + serde::de::DeserializeOwned>(base: &T, patch: &serde_json::Value) -> Result<T, String> {
    if !patch.is_object() {
        return Err("expected a JSON object".into());
    }
    let mut v = serde_json::to_value(base).map_err(|e| e.to_string())?;
    merge_json(&mut v, patch);
    serde_json::from_value(v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_parse() {
        let c = Config::parse("").unwrap();
        assert_eq!(c, Config::default());
        let c = Config::parse(
            "[auth]\nadmin_password = \"x\"\n[rx0]\nsym_rate = 1e6\nmodcod = \"qpsk3/4\"\n[rx0.udp]\nenabled = true\ndest = \"127.0.0.1:5000\"\n",
        )
        .unwrap();
        assert_eq!(c.rx0.rx.modcod, ModcodSel::Fixed("qpsk3/4".parse().unwrap()));
        assert!(c.rx0.udp.enabled);
        assert_eq!(c.auth.admin_password, "x");
        assert!(Config::parse("[rx0]\nsym_rate = 1100000\n").is_err(), "not an integer decimation");
        assert!(Config::parse("[rx0]\nsym_rate = 33333\n").is_ok());
        assert!(Config::parse("[rx0]\nmodcod = \"8psk\"\n").is_err());
        // 8PSK and short frames (1.14): the frame size is its own field
        let c = Config::parse("[rx0]\nmodcod = \"8psk2/3\"\nshort = true\npilots = true\n").unwrap();
        assert_eq!(c.rx0.rx.fixed_code(), Some("8psk2/3 short".parse().unwrap()));
        assert!(Config::parse("[rx0]\nmodcod = \"8psk2/3 short\"\n").is_err());
        assert!(Config::parse("[rx0]\nmodcod = \"qpsk9/10\"\nshort = true\n").is_err());
        assert!(Config::parse("[rx0]\nmodcod = \"auto\"\nshort = true\n").is_ok());
        assert!(Config::parse("[tx]\nmodcod = \"8psk9/10\"\nshort = true\n").is_err());
        let c = Config::parse("[tx]\nmodcod = \"8psk5/6\"\nshort = true\n").unwrap();
        assert_eq!(c.tx.tx.modcod(), "8psk5/6 short".parse().unwrap());
    }

    #[test]
    fn display_defaults_from_toml() {
        let c = Config::parse("[spectrum.display]\nauto = false\nmin_db = -120\nmax_db = -30\noccupancy_threshold_db = 7.5\noccupancy_hysteresis_db = 2.5\n").unwrap();
        assert_eq!(c.spectrum.display.min_db, -120.0);
        assert_eq!(c.spectrum.display.occupancy_threshold_db, 7.5);
        assert_eq!(c.spectrum.display.occupancy_hysteresis_db, 2.5);
        for key in ["occupancy_threshold_db", "occupancy_hysteresis_db"] {
            for bad in ["nan", "inf", "-1", "61"] {
                assert!(Config::parse(&format!("[spectrum.display]\n{key} = {bad}\n")).is_err());
            }
        }
        assert!(Config::parse("[spectrum.display]\noccupancy_hysteresis_db = 0\n").is_ok());
    }

    #[test]
    fn decimation() {
        let mut r = RxConfig::default();
        for (rate, d) in [(333e3, 18), (333333.0, 18), (1e6, 6), (2e6, 3), (250e3, 24), (187.5e3, 32), (125e3, 48), (33333.0, 180)] {
            r.sym_rate = rate;
            let (cr, fd, sr) = r.decimation(12e6).unwrap_or_else(|e| panic!("{rate}: {e}"));
            assert_eq!(cr * fd, d, "{rate}");
            assert!((sr - 6e6 / d as f64).abs() < 1e-6, "exact rate {sr}");
        }
        r.sym_rate = 33000.0; // 181.8: within 0.5 % of 182 (32967 S/s)
        let (cr, fd, sr) = r.decimation(12e6).unwrap();
        assert_eq!(cr * fd, 182);
        assert!((sr - 6e6 / 182.0).abs() < 1e-6);
        r.sym_rate = 1.1e6; // 5.45
        assert!(r.decimation(12e6).is_err());
        r.sym_rate = 700e3; // 8.57
        assert!(r.decimation(12e6).is_err());
        assert!(sym_rate_min(12e6) < 33333.0);
    }

    fn t_with_cal() -> TxConfig {
        TxConfig { power_cal: Some(PowerCal { dbm_0dbfs: Some(5.0), ..Default::default() }), ..Default::default() }
    }

    #[test]
    fn tx_rates_and_validation() {
        for (sr, sps) in [(33000.0, 364), (66000.0, 182), (125e3, 96), (250e3, 48), (333000.0, 36), (500e3, 24), (1e6, 12), (1.5e6, 8), (2e6, 6)] {
            let (s, exact) = tx_sym_rate(sr, 12e6).unwrap();
            assert_eq!(s, sps, "{sr}");
            assert!((exact - 12e6 / sps as f64).abs() < 1e-9);
            assert!(TX_SYM_RATES.contains(&sr));
        }
        assert!(tx_sym_rate(3e6, 12e6).is_err(), "above 2 MS/s");
        assert!(tx_sym_rate(20e3, 12e6).is_err());
        let c = TxCfg::default();
        c.validate(12e6).unwrap();
        let mut t = c.tx.clone();
        t.freq_hz = 2400.2e6;
        assert!(t.validate(12e6, c.band()).is_err(), "outside the uplink band");
        t.freq_hz = 2401.6e6; // 333k x 1.35 / 2 = 225 kHz: below 2401.5
        assert!(t.validate(12e6, c.band()).is_err());
        t.freq_hz = 2401.75e6;
        t.validate(12e6, c.band()).unwrap();
        t.modcod = ModcodSel::Auto;
        assert!(t.validate(12e6, c.band()).is_err());
        let mut t = c.tx.clone();
        t.offset_hz = 0.0;
        t.carrier_only = true;
        assert!(t.validate(12e6, c.band()).is_err());
        assert!(Config::parse("[tx]\nsym_rate = 66000\ncallsign = \"M0XYZ\"\n").is_ok());
        assert!(Config::parse("[tx]\natten_db = 100\n").is_err());
        // key-frame budget modes, the power calibration (a sub-table of [tx])
        let c = Config::parse("[tx]\nkeyframe_mode = \"manual\"\nkeyframe_ms = 400\n[tx.power_cal]\npoints = [[2400e6, 7.5], [2410e6, 7.0]]\nnote = \"SMA\"\n").unwrap();
        assert_eq!((c.tx.tx.keyframe_mode.as_str(), c.tx.tx.keyframe_ms), ("manual", 400.0));
        assert_eq!(c.tx.tx.power_cal.as_ref().unwrap().dbm_0dbfs_at(2405e6), Some(7.25));
        assert!(Config::parse("[tx]\nkeyframe_mode = \"fixed\"\n").is_err());
        assert!(Config::parse("[tx.power_cal]\nnote = \"x\"\n").is_err(), "a calibration needs a value");
        assert!(Config::parse("[tx]\n").unwrap().tx.tx.power_cal.is_none());
        let t = patched(&TxConfig::default(), &serde_json::json!({"power_cal": {"dbm_0dbfs": 6.0}})).unwrap();
        assert_eq!(t.power_cal.unwrap().dbm_0dbfs, Some(6.0));
        let t = patched(&t_with_cal(), &serde_json::json!({"power_cal": null})).unwrap();
        assert!(t.power_cal.is_none(), "null removes the calibration");
    }

    #[test]
    fn patch() {
        let r = RxConfig::default();
        let p = patched(&r, &serde_json::json!({"sym_rate": 1e6, "scan": {"relock_s": 9.0}, "modcod": "qpsk1/2"})).unwrap();
        assert_eq!(p.sym_rate, 1e6);
        assert_eq!(p.scan.relock_s, 9.0);
        assert_eq!(p.scan.dwell_frames, r.scan.dwell_frames);
        assert_eq!(p.modcod, ModcodSel::Fixed(plutosat_dsp::modcod::Modcod::DEFAULT));
        assert!(patched(&r, &serde_json::json!({"modcod": "x"})).is_err());
    }
}
