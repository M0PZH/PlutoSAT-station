//! AD9363 global settings (RX LO, ADC rate, RF bandwidth, gain) through
//! plutosat-hw's IIO access, or a simulated radio.

use crate::config::RadioCfg;
use plutosat_hw::{Ad9361, GainMode};
use serde_json::{json, Value};
use std::sync::Mutex;

pub trait Radio: Send + Sync {
    /// Apply `new`; `old` (the settings in force) limits the writes to what
    /// changed (None: write everything that differs from the device).
    fn apply(&self, new: &RadioCfg, old: Option<&RadioCfg>) -> Result<(), String>;
    /// The state for the API (`cfg` fills in what the device cannot tell).
    fn state(&self, cfg: &RadioCfg) -> Value;
    fn kind(&self) -> &'static str;
}

fn gain_mode(s: &str) -> GainMode {
    match s {
        "manual" => GainMode::Manual,
        "fast_attack" => GainMode::FastAttack,
        "hybrid" => GainMode::Hybrid,
        _ => GainMode::SlowAttack,
    }
}

/// The board's AD9363.
pub struct BoardRadio;

impl Radio for BoardRadio {
    fn apply(&self, new: &RadioCfg, old: Option<&RadioCfg>) -> Result<(), String> {
        if !new.manage {
            return Ok(());
        }
        let ad = Ad9361::open().map_err(|e| e.to_string())?;
        fn e(what: &'static str) -> impl Fn(plutosat_hw::Error) -> String {
            move |err| format!("{what}: {err}")
        }
        let differs = |a: f64, b: Option<f64>| b.is_none_or(|b| (a - b).abs() > 0.5);
        // the rate: only when it differs from the device (a rewrite recalibrates)
        if differs(new.adc_rate_hz, ad.rx_sample_rate().ok()) {
            ad.set_rx_sample_rate(new.adc_rate_hz).map_err(e("in_voltage_sampling_frequency"))?;
        }
        if old.is_none_or(|o| o.rf_bandwidth_hz != new.rf_bandwidth_hz) {
            ad.set_rx_rf_bandwidth(new.rf_bandwidth_hz).map_err(e("in_voltage_rf_bandwidth"))?;
        }
        if differs(new.rx_lo_hz, ad.rx_lo().ok()) {
            ad.set_rx_lo(new.rx_lo_hz).map_err(e("RX LO"))?;
        }
        if old.is_none_or(|o| o.gain_mode != new.gain_mode) {
            ad.set_gain_mode(0, gain_mode(&new.gain_mode)).map_err(e("in_voltage0_gain_control_mode"))?;
            // rx1 (the narrowband polarisation) the same; absent in 1R1T mode
            let _ = ad.set_gain_mode(1, gain_mode(&new.gain_mode));
        }
        if new.gain_mode == "manual" && old.is_none_or(|o| o.gain_db != new.gain_db || o.gain_mode != new.gain_mode) {
            ad.set_rx_gain(0, new.gain_db).map_err(e("in_voltage0_hardwaregain"))?;
            let _ = ad.set_rx_gain(1, new.gain_db);
        }
        Ok(())
    }

    fn state(&self, cfg: &RadioCfg) -> Value {
        let ad = Ad9361::open().ok();
        let rd = |f: &dyn Fn(&Ad9361) -> plutosat_hw::Result<f64>| ad.as_ref().and_then(|a| f(a).ok());
        json!({
            "rx_lo_hz": rd(&|a| a.rx_lo()).unwrap_or(cfg.rx_lo_hz),
            "adc_rate_hz": rd(&|a| a.rx_sample_rate()).unwrap_or(cfg.adc_rate_hz),
            "rf_bandwidth_hz": rd(&|a| a.phy.attr_f64("in_voltage_rf_bandwidth")).unwrap_or(cfg.rf_bandwidth_hz),
            "gain_mode": ad.as_ref().and_then(|a| a.gain_mode(0).ok()).unwrap_or_else(|| cfg.gain_mode.clone()),
            "gain_db": rd(&|a| a.rx_gain(0)).unwrap_or(cfg.gain_db),
            "rssi_db": rd(&|a| a.rssi(0)),
            "rssi1_db": rd(&|a| a.rssi(1)),
            "managed": cfg.manage,
            "lnb_lo_hz": cfg.lnb_lo_hz,
        })
    }

    fn kind(&self) -> &'static str {
        "board"
    }
}

/// A radio that only remembers its settings.
#[derive(Default)]
pub struct SimRadio {
    last: Mutex<Option<RadioCfg>>,
}

impl Radio for SimRadio {
    fn apply(&self, new: &RadioCfg, _old: Option<&RadioCfg>) -> Result<(), String> {
        *self.last.lock().unwrap() = Some(new.clone());
        Ok(())
    }

    fn state(&self, cfg: &RadioCfg) -> Value {
        json!({
            "rx_lo_hz": cfg.rx_lo_hz, "adc_rate_hz": cfg.adc_rate_hz, "rf_bandwidth_hz": cfg.rf_bandwidth_hz,
            "gain_mode": cfg.gain_mode, "gain_db": cfg.gain_db, "rssi_db": null, "rssi1_db": null, "managed": cfg.manage,
            "lnb_lo_hz": cfg.lnb_lo_hz,
        })
    }

    fn kind(&self) -> &'static str {
        "sim"
    }
}
