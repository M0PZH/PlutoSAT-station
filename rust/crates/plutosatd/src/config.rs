//! Configuration file (TOML) and the run-time configuration objects of the
//! REST API. Every key has a default; see `station/docs/api.md` section 5.

use crate::rx::scan::ScanCfg;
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
        let c: Config = toml::from_str(s).map_err(|e| e.to_string())?;
        c.radio.validate()?;
        for (i, s) in [&c.rx0, &c.rx1].iter().enumerate() {
            s.rx.validate(c.radio.adc_rate_hz).map_err(|e| format!("rx{i}: {e}"))?;
            s.udp.validate().map_err(|e| format!("rx{i}.udp: {e}"))?;
        }
        c.spectrum.validate()?;
        c.nb.validate().map_err(|e| format!("nb: {e}"))?;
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

/// MODCOD of a slot: a fixed one or the software scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModcodSel {
    Auto,
    Fixed(Modcod),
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
        s.parse::<Modcod>().map(ModcodSel::Fixed).map_err(serde::de::Error::custom)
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
    pub rolloff: f64,
    pub gold: u32,
    pub iterations: u32,
    pub ddc_gain: u32,
    pub scan: ScanCfg,
    pub auto_start: bool,
}

impl Default for RxConfig {
    fn default() -> Self {
        RxConfig {
            offset_hz: 0.0,
            sym_rate: 333e3,
            modcod: ModcodSel::Auto,
            pilots: false,
            rolloff: 0.35,
            gold: 0,
            iterations: 30,
            ddc_gain: 4,
            scan: ScanCfg::default(),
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
    /// The receiver parameters for a hypothesis (plutosat-dsp picks the
    /// decimation R x D).
    pub fn rx_params(&self, adc_rate: f64, modcod: Modcod, pilots: bool) -> plutosat_dsp::dvbs2::rx::RxParams {
        plutosat_dsp::dvbs2::rx::RxParams {
            sym_rate: snap_sym_rate(self.sym_rate, adc_rate),
            adc_rate: adc_rule(adc_rate),
            decim: None,
            modcod,
            pilots,
            rolloff: self.rolloff,
            gold: self.gold,
            offset_hz: self.offset_hz,
            ddc_gain: self.ddc_gain,
            iterations: self.iterations,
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
        self.scan.validate()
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
    pub source: String,
    pub fps: f64,
}

impl Default for SpectrumCfg {
    fn default() -> Self {
        SpectrumCfg { source: "rx0".into(), fps: 30.0 }
    }
}

impl SpectrumCfg {
    pub fn validate(&self) -> Result<(), String> {
        if self.source != "rx0" {
            return Err(format!("spectrum source '{}' (only rx0 for now)", self.source));
        }
        if !(1.0..=60.0).contains(&self.fps) {
            return Err(format!("fps {} outside 1..60", self.fps));
        }
        Ok(())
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
    /// Frame rate of a user's zoom (4096 points of the 48 kHz channel,
    /// computed on the ARM; above 11.7 the frames overlap).
    pub zoom_fps: f64,
    /// User channels (1..4; the rest is left for background decoders).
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
}

impl Default for NbCfg {
    fn default() -> Self {
        NbCfg {
            enabled: true,
            source: "rx1".into(),
            centre_hz: 739.75e6,
            fps: 30.0,
            zoom_fps: 11.7,
            user_channels: 4,
            audio_block_ms: 30.0,
            audio_max_ms: 200.0,
            meter_hz: 10.0,
            recentre_hz: 12e3,
            linger_s: 3.0,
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
        if !(1..=4).contains(&self.user_channels) {
            return Err(format!("user_channels {} outside 1..4", self.user_channels));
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
        if !(2e3..=15e3).contains(&self.recentre_hz) {
            return Err(format!("recentre_hz {} outside 2000..15000", self.recentre_hz));
        }
        Ok(())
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
    /// sim: the simulated DATV signal.
    pub sim_modcod: String,
    pub sim_pilots: bool,
    pub sim_sym_rate: f64,
    pub sim_offset_hz: f64,
    pub sim_esn0_db: f64,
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
