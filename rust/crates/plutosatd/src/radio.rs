//! AD9363 global settings (RX LO, ADC rate, RF bandwidth, gain) through
//! plutosat-hw's IIO access, or a simulated radio.

use crate::config::RadioCfg;
use plutosat_hw::{Ad9361, GainMode};
use serde_json::{json, Value};
use std::sync::Mutex;

/// The AD9363 transmit side for the TX slot.
#[derive(Debug, Clone, PartialEq)]
pub struct TxRf {
    /// DAC rate (the AD9363 runs TX and RX at the same rate: written only
    /// when it differs).
    pub fs: f64,
    pub lo_hz: f64,
    pub atten_db: f64,
    /// DAC channel 0 takes its data from the PL (the DVB-S2 core).
    pub dac_pl: bool,
}

pub trait Radio: Send + Sync {
    /// Apply the transmit settings (TX slot).
    fn tx_apply(&self, _rf: &TxRf) -> Result<(), String> {
        Ok(())
    }
    /// Only the TX attenuation (on air / idle).
    fn tx_atten(&self, _db: f64) -> Result<(), String> {
        Ok(())
    }
    /// The transmit side as the device reports it (TX LO, attenuation).
    fn tx_state(&self) -> Value {
        Value::Null
    }
    /// The AD9363 BIST loopback (debugfs `loopback`, read only): 0 off,
    /// 1 digital TX -> RX, 2 RX -> TX; None when it cannot be read.
    fn loopback(&self) -> Option<u32> {
        None
    }

    /// Apply `new`; `old` (the settings in force) limits the writes to what
    /// changed (None: write everything that differs from the device).
    fn apply(&self, new: &RadioCfg, old: Option<&RadioCfg>) -> Result<(), String>;
    /// The state for the API (`cfg` fills in what the device cannot tell).
    fn state(&self, cfg: &RadioCfg) -> Value;
    fn kind(&self) -> &'static str;
}

/// The loopback for the API: "off", "digital" (rx0 receives the TX
/// baseband: rx offset = tx offset), "rx_to_tx" (the receiver's data is
/// sent), "mode N", or null (unknown).
pub fn loopback_json(mode: Option<u32>) -> Value {
    match mode {
        None => Value::Null,
        Some(0) => "off".into(),
        Some(1) => "digital".into(),
        Some(2) => "rx_to_tx".into(),
        Some(n) => format!("mode {n}").into(),
    }
}

/// The AD9363's maximum TX attenuation. The second TX output (TX2, IIO
/// channel 1) is not used: a managed radio keeps it there, as its LO-related
/// spurs otherwise reach rx1 (~10 dB more noise at the default -10 dB).
pub const TX_ATTEN_MAX_DB: f64 = 89.75;

/// TX2 to maximum attenuation (absent in 1R1T mode: the error is returned
/// for the log, callers ignore it).
fn tx2_off(ad: &Ad9361) -> Result<(), String> {
    ad.set_tx_attenuation(1, TX_ATTEN_MAX_DB).map_err(|e| format!("TX2 attenuation: {e}"))
}

fn gain_mode(s: &str) -> GainMode {
    match s {
        "manual" => GainMode::Manual,
        "fast_attack" => GainMode::FastAttack,
        "hybrid" => GainMode::Hybrid,
        _ => GainMode::SlowAttack,
    }
}

/// The board's AD9363 (`manage = false`: never touched).
pub struct BoardRadio {
    pub manage: bool,
}

impl Radio for BoardRadio {
    fn tx_apply(&self, rf: &TxRf) -> Result<(), String> {
        if !self.manage {
            return Ok(());
        }
        let ad = Ad9361::open().map_err(|e| e.to_string())?;
        if ad.tx_sample_rate().ok().is_none_or(|f| (f - rf.fs).abs() > 0.5) {
            ad.set_tx_sample_rate(rf.fs).map_err(|e| format!("out_voltage_sampling_frequency: {e}"))?;
        }
        ad.set_tx_lo(rf.lo_hz).map_err(|e| format!("TX LO: {e}"))?;
        ad.set_tx_attenuation(0, rf.atten_db).map_err(|e| format!("TX attenuation: {e}"))?;
        let _ = tx2_off(&ad);
        if rf.dac_pl {
            ad.set_dac_source(0, plutosat_hw::DacSource::Dma)
                .and_then(|_| ad.set_dac_source(1, plutosat_hw::DacSource::Dma))
                .map_err(|e| format!("DAC data source (debugfs direct_reg_access): {e}"))?;
        }
        Ok(())
    }

    fn tx_atten(&self, db: f64) -> Result<(), String> {
        if !self.manage {
            return Ok(());
        }
        let ad = Ad9361::open().map_err(|e| e.to_string())?;
        ad.set_tx_attenuation(0, db).map_err(|e| format!("TX attenuation: {e}"))?;
        let _ = tx2_off(&ad);
        Ok(())
    }

    fn tx_state(&self) -> Value {
        let ad = Ad9361::open().ok();
        json!({
            "tx_lo_hz": ad.as_ref().and_then(|a| a.tx_lo().ok()),
            "atten_db": ad.as_ref().and_then(|a| a.tx_attenuation(0).ok()),
            "tx2_atten_db": ad.as_ref().and_then(|a| a.tx_attenuation(1).ok()),
            "dac_rate_hz": ad.as_ref().and_then(|a| a.tx_sample_rate().ok()),
            "loopback": loopback_json(ad.as_ref().and_then(|a| a.bist_loopback().ok())),
        })
    }

    fn loopback(&self) -> Option<u32> {
        Ad9361::open().ok()?.bist_loopback().ok()
    }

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
        // TX2 unused: at start (and whenever it was moved) to maximum attenuation
        if old.is_none() || ad.tx_attenuation(1).ok().is_some_and(|a| a < TX_ATTEN_MAX_DB - 0.1) {
            if let Err(err) = tx2_off(&ad) {
                tracing::warn!("{err}");
            }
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
            "tx2_atten_db": rd(&|a| a.tx_attenuation(1)),
            "loopback": loopback_json(ad.as_ref().and_then(|a| a.bist_loopback().ok())),
            "managed": cfg.manage,
            "lnb_lo_hz": cfg.lnb_lo_hz,
        })
    }

    fn kind(&self) -> &'static str {
        "board"
    }
}

/// A radio that only remembers its settings. Its loopback is "digital"
/// (1): the simulated TX core feeds the simulated receiver as the AD9363's
/// digital loopback would (rx0 at the TX offset).
pub struct SimRadio {
    last: Mutex<Option<RadioCfg>>,
    pub tx: Mutex<Option<TxRf>>,
    pub loopback: Mutex<Option<u32>>,
}

impl Default for SimRadio {
    fn default() -> Self {
        SimRadio { last: Mutex::new(None), tx: Mutex::new(None), loopback: Mutex::new(Some(1)) }
    }
}

impl Radio for SimRadio {
    fn tx_apply(&self, rf: &TxRf) -> Result<(), String> {
        *self.tx.lock().unwrap() = Some(rf.clone());
        Ok(())
    }

    fn tx_atten(&self, db: f64) -> Result<(), String> {
        if let Some(t) = self.tx.lock().unwrap().as_mut() {
            t.atten_db = db;
        }
        Ok(())
    }

    fn tx_state(&self) -> Value {
        let t = self.tx.lock().unwrap().clone();
        json!({"tx_lo_hz": t.as_ref().map(|t| t.lo_hz), "atten_db": t.as_ref().map(|t| t.atten_db),
               "tx2_atten_db": t.as_ref().map(|_| TX_ATTEN_MAX_DB), "dac_rate_hz": t.as_ref().map(|t| t.fs),
               "loopback": loopback_json(self.loopback())})
    }

    fn loopback(&self) -> Option<u32> {
        *self.loopback.lock().unwrap()
    }

    fn apply(&self, new: &RadioCfg, _old: Option<&RadioCfg>) -> Result<(), String> {
        *self.last.lock().unwrap() = Some(new.clone());
        Ok(())
    }

    fn state(&self, cfg: &RadioCfg) -> Value {
        json!({
            "rx_lo_hz": cfg.rx_lo_hz, "adc_rate_hz": cfg.adc_rate_hz, "rf_bandwidth_hz": cfg.rf_bandwidth_hz,
            "gain_mode": cfg.gain_mode, "gain_db": cfg.gain_db, "rssi_db": null, "rssi1_db": null, "managed": cfg.manage,
            "tx2_atten_db": if cfg.manage { Some(TX_ATTEN_MAX_DB) } else { None },
            "loopback": loopback_json(self.loopback()), "lnb_lo_hz": cfg.lnb_lo_hz,
        })
    }

    fn kind(&self) -> &'static str {
        "sim"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_names() {
        let names: Vec<Value> = [None, Some(0), Some(1), Some(2), Some(7)].into_iter().map(loopback_json).collect();
        assert_eq!(names, [Value::Null, "off".into(), "digital".into(), "rx_to_tx".into(), "mode 7".into()]);
        let r = SimRadio::default();
        assert_eq!(r.state(&RadioCfg::default())["loopback"], "digital");
        assert_eq!(r.tx_state()["loopback"], "digital");
        *r.loopback.lock().unwrap() = Some(0);
        assert_eq!(r.state(&RadioCfg::default())["loopback"], "off");
    }

    #[test]
    fn tx2_reported_at_max_attenuation() {
        let r = SimRadio::default();
        let managed = RadioCfg { manage: true, ..RadioCfg::default() };
        assert_eq!(r.state(&managed)["tx2_atten_db"], TX_ATTEN_MAX_DB);
        assert!(r.state(&RadioCfg { manage: false, ..managed })["tx2_atten_db"].is_null());
        assert!(r.tx_state()["tx2_atten_db"].is_null());
        r.tx_apply(&TxRf { fs: 12e6, lo_hz: 2.4e9, atten_db: 30.0, dac_pl: true }).unwrap();
        assert_eq!(r.tx_state()["tx2_atten_db"], TX_ATTEN_MAX_DB);
    }
}
