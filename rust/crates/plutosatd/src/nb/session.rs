//! Narrowband session settings (the REST / WebSocket `nb` session object),
//! their validation and what they mean for the demodulator.

use plutosat_dsp::nbdemod::{ssb_edges, AgcConfig, DemodConfig, Mode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MODES: [&str; 3] = ["usb", "lsb", "cw"];
pub const SSB_FILTERS: [f64; 3] = [2400.0, 2700.0, 3000.0];
pub const CW_FILTERS: [f64; 2] = [200.0, 500.0];
pub const AGC_PRESETS: [&str; 4] = ["fast", "medium", "slow", "off"];
/// Half the overview span: how far from the overview centre a VFO may be.
pub const VFO_SPAN_HALF: f64 = 300e3;

/// A user's receiver settings. Frequencies are AD9363 RF (IF) Hz.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SessionCfg {
    /// Dial frequency: the (suppressed) carrier for USB / LSB, the carrier
    /// that sounds at the pitch for CW. 0 = the overview centre.
    pub freq_hz: f64,
    pub mode: String,
    /// SSB: 2400 | 2700 | 3000; CW: 200 | 500.
    pub filter_hz: f64,
    /// "fast" | "medium" | "slow" | "off".
    pub agc: String,
    /// Gain with the AGC off, dB.
    pub manual_gain_db: f64,
    pub cw_pitch_hz: f64,
    /// Shown to the other users (a callsign, say): up to 16 characters
    /// (letters, digits, space, / - _ .), "" = none.
    pub name: String,
}

impl Default for SessionCfg {
    fn default() -> Self {
        SessionCfg { freq_hz: 0.0, mode: "usb".into(), filter_hz: 2700.0, agc: "medium".into(), manual_gain_db: 50.0, cw_pitch_hz: 700.0, name: String::new() }
    }
}

/// A session name as shown to others: letters, digits, space and / - _ .,
/// at most 16 characters, trimmed.
pub fn sanitize_name(s: &str) -> String {
    let v: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || " /-_.".contains(*c)).take(16).collect();
    v.trim().to_string()
}

impl SessionCfg {
    pub fn mode(&self) -> Mode {
        self.mode.parse().unwrap_or(Mode::Usb)
    }

    pub fn filters(mode: &str) -> &'static [f64] {
        if mode == "cw" {
            &CW_FILTERS
        } else {
            &SSB_FILTERS
        }
    }

    /// The default filter of a mode.
    pub fn default_filter(mode: &str) -> f64 {
        if mode == "cw" {
            500.0
        } else {
            2700.0
        }
    }

    /// Apply a partial update: a mode change without a filter in the patch
    /// picks the new mode's default filter when the old one does not fit.
    pub fn patched(&self, patch: &Value) -> Result<SessionCfg, String> {
        let mut n: SessionCfg = crate::config::patched(self, patch)?;
        n.mode = n.mode.to_ascii_lowercase();
        n.name = sanitize_name(&n.name);
        if patch.get("filter_hz").is_none() && !Self::filters(&n.mode).contains(&n.filter_hz) {
            n.filter_hz = Self::default_filter(&n.mode);
        }
        Ok(n)
    }

    /// Check against the overview (centre) and the radio (LO, ADC rate).
    pub fn validate(&self, overview_centre: f64, lo: f64, fs: f64) -> Result<(), String> {
        if !MODES.contains(&self.mode.as_str()) {
            return Err(format!("mode '{}' (usb, lsb, cw)", self.mode));
        }
        if !Self::filters(&self.mode).contains(&self.filter_hz) {
            return Err(format!("filter_hz {} for {} ({:?})", self.filter_hz, self.mode, Self::filters(&self.mode)));
        }
        if !AGC_PRESETS.contains(&self.agc.as_str()) {
            return Err(format!("agc '{}' (fast, medium, slow, off)", self.agc));
        }
        if !(-20.0..=100.0).contains(&self.manual_gain_db) {
            return Err(format!("manual_gain_db {} outside -20..100", self.manual_gain_db));
        }
        if !(300.0..=1200.0).contains(&self.cw_pitch_hz) {
            return Err(format!("cw_pitch_hz {} outside 300..1200", self.cw_pitch_hz));
        }
        if !self.freq_hz.is_finite() || (self.freq_hz - overview_centre).abs() > VFO_SPAN_HALF {
            return Err(format!(
                "freq_hz {:.0} outside the overview {:.0} .. {:.0}",
                self.freq_hz,
                overview_centre - VFO_SPAN_HALF,
                overview_centre + VFO_SPAN_HALF
            ));
        }
        if (self.freq_hz - lo).abs() > fs / 2.0 - 30e3 {
            return Err(format!("freq_hz {:.0} outside the receiver's band (LO {lo:.0} +- {:.0})", self.freq_hz, fs / 2.0 - 30e3));
        }
        Ok(())
    }

    /// Audio passband, Hz (-6 dB edges).
    pub fn audio_band(&self) -> (f64, f64) {
        match self.mode() {
            Mode::Cw => (self.cw_pitch_hz - self.filter_hz / 2.0, self.cw_pitch_hz + self.filter_hz / 2.0),
            _ => ssb_edges(self.filter_hz),
        }
    }

    /// RF passband (low, high), Hz: what to draw on the waterfall.
    pub fn rf_band(&self) -> (f64, f64) {
        let f = self.freq_hz;
        match self.mode() {
            Mode::Usb => {
                let (lo, hi) = ssb_edges(self.filter_hz);
                (f + lo, f + hi)
            }
            Mode::Lsb => {
                let (lo, hi) = ssb_edges(self.filter_hz);
                (f - hi, f - lo)
            }
            Mode::Cw => (f - self.filter_hz / 2.0, f + self.filter_hz / 2.0),
        }
    }

    /// Centre of the RF passband.
    pub fn rf_centre(&self) -> f64 {
        let (a, b) = self.rf_band();
        (a + b) / 2.0
    }

    pub fn agc_config(&self) -> AgcConfig {
        match self.agc.as_str() {
            "fast" => AgcConfig::fast(),
            "slow" => AgcConfig::slow(),
            "off" => AgcConfig::manual(self.manual_gain_db as f32),
            _ => AgcConfig::medium(),
        }
    }

    /// The demodulator configuration (fine tuning is done before it, so
    /// `tune_hz` stays 0).
    pub fn demod_config(&self) -> DemodConfig {
        let mut d = match self.mode() {
            Mode::Cw => DemodConfig::cw(self.filter_hz),
            m => DemodConfig::ssb(m, self.filter_hz),
        };
        d.cw_pitch_hz = self.cw_pitch_hz;
        d.agc = self.agc_config();
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names() {
        assert_eq!(sanitize_name("  M0ABC/P "), "M0ABC/P");
        assert_eq!(sanitize_name("<b>x</b>é"), "bx/b");
        assert_eq!(sanitize_name("ABCDEFGHIJKLMNOPQRS").len(), 16);
    }

    #[test]
    fn patch_and_validate() {
        let c = SessionCfg { freq_hz: 739.7e6, ..Default::default() };
        assert!(c.validate(739.75e6, 744.5e6, 12e6).is_ok());
        let cw = c.patched(&json!({"mode": "CW"})).unwrap();
        assert_eq!((cw.mode.as_str(), cw.filter_hz), ("cw", 500.0));
        let cw2 = cw.patched(&json!({"filter_hz": 200})).unwrap();
        assert_eq!(cw2.filter_hz, 200.0);
        assert!(cw2.validate(739.75e6, 744.5e6, 12e6).is_ok());
        let usb = cw2.patched(&json!({"mode": "usb"})).unwrap();
        assert_eq!(usb.filter_hz, 2700.0);
        assert!(c.patched(&json!({"mode": "lsb", "filter_hz": 500})).unwrap().validate(739.75e6, 744.5e6, 12e6).is_err());
        let far = c.patched(&json!({"freq_hz": 740.2e6})).unwrap();
        assert!(far.validate(739.75e6, 744.5e6, 12e6).unwrap_err().contains("outside the overview"));
        assert!(c.patched(&json!({"agc": "turbo"})).unwrap().validate(739.75e6, 744.5e6, 12e6).is_err());
        assert!(c.patched(&json!({"freq_hz": "x"})).is_err());
    }

    #[test]
    fn bands() {
        let u = SessionCfg { freq_hz: 1e6, filter_hz: 2400.0, ..Default::default() };
        assert_eq!(u.rf_band(), (1e6 + 300.0, 1e6 + 2700.0));
        let l = SessionCfg { mode: "lsb".into(), ..u.clone() };
        assert_eq!(l.rf_band(), (1e6 - 2700.0, 1e6 - 300.0));
        let c = SessionCfg { mode: "cw".into(), filter_hz: 500.0, ..u.clone() };
        assert_eq!(c.rf_band(), (1e6 - 250.0, 1e6 + 250.0));
        assert_eq!(c.audio_band(), (450.0, 950.0));
        assert_eq!(c.demod_config().cw_bandwidth_hz, 500.0);
        assert!(!SessionCfg { agc: "off".into(), ..u }.demod_config().agc.enabled);
    }
}
