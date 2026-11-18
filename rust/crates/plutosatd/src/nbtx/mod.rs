//! Narrowband transmit (api.md section 8): SSB voice from the browser's
//! microphone, CW from typed text, FT8 / FT4 messages in their UTC slots
//! and test tones, through the PL IQ transmitter (`iqtx`) on the AD9363's
//! TX1.
//!
//! | module | what |
//! |---|---|
//! | [`driver`] | what the transmitter core must do (trait), its factory |
//! | [`hw`] | the board driver (iqtx UIO) |
//! | [`fake`] | the simulated core: plays onto the simulated narrowband receiver |
//! | [`source`] | the modulators per mode, the microphone jitter buffer, the FT8 / FT4 scheduler |
//! | [`slot`] | the state machine (off / armed / on air), watchdogs, the transmit thread |
//! | [`ws`] | the uplink WebSocket `/ws/nbtx` |
//! | [`rest`] | `GET /api/nbtx`, `PUT /api/nbtx/config`, `POST /api/nbtx/off` |
//!
//! Narrowband and DATV transmit share the DAC: whichever arms first holds
//! it ([`crate::dac`]) until it is off.
//!
//! Frequencies are uplink RF Hz (2400.000 .. 2400.500 MHz for QO-100):
//! `freq_hz` is the dial (the suppressed carrier of SSB, the carrier of CW,
//! the dial FT8 / FT4 audio offsets and tones count from). The signal is
//! made at 12 kHz complex baseband (0 Hz = dial), interpolated to the
//! core's 48 kS/s; the core's NCO puts the dial at `freq_hz` - TX LO.

pub mod driver;
pub mod fake;
pub mod hw;
pub mod rest;
pub mod slot;
pub mod source;
pub mod ws;

use crate::config::TX_ATTEN_MAX;
use serde::{Deserialize, Serialize};

/// Transmit modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NbTxMode {
    Usb,
    Lsb,
    Cw,
    Ft8,
    Ft4,
    Tone,
    TwoTone,
}

impl NbTxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            NbTxMode::Usb => "usb",
            NbTxMode::Lsb => "lsb",
            NbTxMode::Cw => "cw",
            NbTxMode::Ft8 => "ft8",
            NbTxMode::Ft4 => "ft4",
            NbTxMode::Tone => "tone",
            NbTxMode::TwoTone => "two_tone",
        }
    }

    /// The modes whose output pauses (CW key up, FT8 / FT4 between
    /// transmissions): the attenuation goes to its idle value in the
    /// pauses ("PA gating"), so the TX LO leakage is not sent either.
    pub fn gated(self) -> bool {
        matches!(self, NbTxMode::Cw | NbTxMode::Ft8 | NbTxMode::Ft4)
    }

    pub fn ft8_mode(self) -> Option<plutosat_ft8::Mode> {
        match self {
            NbTxMode::Ft8 => Some(plutosat_ft8::Mode::Ft8),
            NbTxMode::Ft4 => Some(plutosat_ft8::Mode::Ft4),
            _ => None,
        }
    }

    pub const ALL: [NbTxMode; 7] = [NbTxMode::Usb, NbTxMode::Lsb, NbTxMode::Cw, NbTxMode::Ft8, NbTxMode::Ft4, NbTxMode::Tone, NbTxMode::TwoTone];
}

/// The settings of narrowband transmit (REST `config` of `/api/nbtx`;
/// the file's `[nbtx]` section).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NbTxConfig {
    /// Dial frequency (uplink RF), Hz.
    pub freq_hz: f64,
    pub mode: NbTxMode,
    /// TX LO = freq_hz - offset_hz when armed (the LO leakage stays away
    /// from the signal). Tuning on air moves only the NCO while the dial
    /// stays within `nco_max_hz` of the LO.
    pub offset_hz: f64,
    /// AD9363 TX attenuation on air, dB (0 .. 89.75).
    pub atten_db: f64,
    /// Peak level of the IQ samples, dBFS (-40 .. 0).
    pub level_db: f64,
    /// SSB: microphone gain, dB; compression, dB (0 = off); audio band.
    pub mic_gain_db: f32,
    pub compress_db: f32,
    pub ssb_low_hz: f64,
    pub ssb_high_hz: f64,
    /// CW: speed (words per minute, PARIS) and edge time (raised cosine).
    pub cw_wpm: f64,
    pub cw_rise_ms: f64,
    /// FT8 / FT4: audio offset of tone 0 above the dial, Hz.
    pub ft8_audio_hz: f64,
    /// Tone mode: its audio frequency; two-tone mode: both.
    pub tone_hz: f64,
    pub two_tone_hz: [f64; 2],
    /// Microphone jitter buffer: audio is held this long before it is
    /// sent (absorbs the network's jitter), ms.
    pub mic_buffer_ms: f64,
    /// Hard limit of one transmission (on air), s.
    pub timeout_s: f64,
    /// TX stops when the controlling client sent no heartbeat for this long.
    pub heartbeat_s: f64,
}

impl Default for NbTxConfig {
    fn default() -> Self {
        NbTxConfig {
            freq_hz: 2_400_250_000.0,
            mode: NbTxMode::Usb,
            offset_hz: -1_000_000.0,
            atten_db: 40.0,
            // -6 dBFS peak: the AD9363's TX gives two-tone IMD3 -66 dBc here,
            // -50 dBc at -1 dBFS (measured on pluto2, api.md 8.7)
            level_db: -6.0,
            mic_gain_db: 0.0,
            compress_db: 0.0,
            ssb_low_hz: 300.0,
            ssb_high_hz: 2700.0,
            cw_wpm: 20.0,
            cw_rise_ms: 5.0,
            ft8_audio_hz: 1500.0,
            tone_hz: 1000.0,
            two_tone_hz: [700.0, 1900.0],
            mic_buffer_ms: 80.0,
            timeout_s: 600.0,
            heartbeat_s: 3.0,
        }
    }
}

/// The largest |dial - TX LO| (the NCO's range with the AD9363's TX
/// filter and the core's passband in mind), Hz.
pub const NCO_MAX_HZ: f64 = 4_000_000.0;
/// The modes' signal half widths for the band check: CW keying sidebands
/// and the tones' margin, Hz.
const CW_HALF_HZ: f64 = 150.0;
const TONE_HALF_HZ: f64 = 10.0;

impl NbTxConfig {
    /// The signal's extent around the dial: (low, high) Hz.
    pub fn extent(&self) -> (f64, f64) {
        match self.mode {
            NbTxMode::Usb => (self.ssb_low_hz, self.ssb_high_hz),
            NbTxMode::Lsb => (-self.ssb_high_hz, -self.ssb_low_hz),
            NbTxMode::Cw => (-CW_HALF_HZ, CW_HALF_HZ),
            NbTxMode::Ft8 | NbTxMode::Ft4 => {
                let m = self.mode.ft8_mode().unwrap();
                (self.ft8_audio_hz, self.ft8_audio_hz + (m.num_tones() - 1) as f64 * m.tone_spacing() as f64 + m.tone_spacing() as f64)
            }
            NbTxMode::Tone => (self.tone_hz - TONE_HALF_HZ, self.tone_hz + TONE_HALF_HZ),
            NbTxMode::TwoTone => {
                let (a, b) = (self.two_tone_hz[0].min(self.two_tone_hz[1]), self.two_tone_hz[0].max(self.two_tone_hz[1]));
                (a - TONE_HALF_HZ, b + TONE_HALF_HZ)
            }
        }
    }

    /// The RF range the signal occupies.
    pub fn rf_range(&self) -> (f64, f64) {
        let (a, b) = self.extent();
        (self.freq_hz + a, self.freq_hz + b)
    }

    pub fn tx_lo_hz(&self) -> f64 {
        self.freq_hz - self.offset_hz
    }

    pub fn validate(&self, band: (f64, f64)) -> Result<(), String> {
        let (lo, hi) = self.rf_range();
        if lo < band.0 - 0.5 || hi > band.1 + 0.5 {
            return Err(format!(
                "freq_hz {:.0}, {}: the signal ({:.0} .. {:.0} Hz) must lie within the narrowband uplink band {:.0} .. {:.0}",
                self.freq_hz,
                self.mode.as_str(),
                lo,
                hi,
                band.0,
                band.1
            ));
        }
        if !(10e3..=NCO_MAX_HZ).contains(&self.offset_hz.abs()) {
            return Err(format!("offset_hz {:.0}: |offset| 10 kHz .. {NCO_MAX_HZ:.0} (the LO leakage must stay off the signal)", self.offset_hz));
        }
        if !(325e6..=3.8e9).contains(&self.tx_lo_hz()) {
            return Err(format!("TX LO {:.0} outside 325 MHz .. 3.8 GHz", self.tx_lo_hz()));
        }
        if !(0.0..=TX_ATTEN_MAX).contains(&self.atten_db) {
            return Err(format!("atten_db {} outside 0 .. {TX_ATTEN_MAX}", self.atten_db));
        }
        let ssb = plutosat_dsp::nbmod::SsbConfig {
            sideband: plutosat_dsp::nbmod::Sideband::Usb,
            low_hz: self.ssb_low_hz,
            high_hz: self.ssb_high_hz,
            mic_gain_db: self.mic_gain_db,
            compress_db: self.compress_db,
        };
        ssb.validate().map_err(|e| e.0)?;
        plutosat_dsp::nbmod::CwKeyer::new(self.cw_wpm, self.cw_rise_ms, plutosat_dsp::nbmod::FS_BB).map_err(|e| e.0)?;
        let amax = plutosat_dsp::nbmod::AUDIO_MAX_HZ;
        if !(100.0..=amax - 100.0).contains(&self.ft8_audio_hz) {
            return Err(format!("ft8_audio_hz {} outside 100 .. {}", self.ft8_audio_hz, amax - 100.0));
        }
        for (n, f) in [("tone_hz", self.tone_hz), ("two_tone_hz", self.two_tone_hz[0]), ("two_tone_hz", self.two_tone_hz[1])] {
            if !(100.0..=amax).contains(&f) {
                return Err(format!("{n} {f} outside 100 .. {amax}"));
            }
        }
        for (name, v, lo, hi) in [
            ("level_db", self.level_db, -40.0, 0.0),
            ("mic_buffer_ms", self.mic_buffer_ms, 20.0, 1000.0),
            ("timeout_s", self.timeout_s, 10.0, 7200.0),
            ("heartbeat_s", self.heartbeat_s, 1.0, 30.0),
        ] {
            if !(lo..=hi).contains(&v) {
                return Err(format!("{name} {v} outside {lo} .. {hi}"));
            }
        }
        Ok(())
    }
}

/// The `[nbtx]` section: the settings and what only the file sets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NbTxCfg {
    /// false: no narrowband transmit (the iqtx core is left alone).
    pub enabled: bool,
    #[serde(flatten)]
    pub tx: NbTxConfig,
    /// The uplink band the signal must lie in (default: the QO-100
    /// narrowband uplink 2400.000 .. 2400.500 MHz).
    pub band_min_hz: f64,
    pub band_max_hz: f64,
    /// Attenuation while not sending (armed, off, PA-gated pauses), dB.
    pub idle_atten_db: f64,
    /// Armed without going on air for this long: off.
    pub arm_timeout_s: f64,
    /// Downlink - uplink of the transponder (QO-100 NB: 8089.5 MHz): the
    /// front end's "TX follows RX" and the simulation use it.
    pub xpdr_offset_hz: f64,
    /// PA gating (CW, FT8 / FT4): the on-air attenuation stays this long
    /// after the last keyed sample, s.
    pub gate_hang_s: f64,
}

impl Default for NbTxCfg {
    fn default() -> Self {
        NbTxCfg {
            enabled: true,
            tx: NbTxConfig::default(),
            band_min_hz: 2_400_000_000.0,
            band_max_hz: 2_400_500_000.0,
            idle_atten_db: TX_ATTEN_MAX,
            arm_timeout_s: 120.0,
            xpdr_offset_hz: 8_089_500_000.0,
            gate_hang_s: 1.0,
        }
    }
}

impl NbTxCfg {
    pub fn band(&self) -> (f64, f64) {
        (self.band_min_hz, self.band_max_hz)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(self.band_min_hz < self.band_max_hz && self.band_min_hz >= 70e6 && self.band_max_hz <= 6e9) {
            return Err(format!("band {} .. {}", self.band_min_hz, self.band_max_hz));
        }
        if !(0.0..=TX_ATTEN_MAX).contains(&self.idle_atten_db) {
            return Err(format!("idle_atten_db {}", self.idle_atten_db));
        }
        if !(5.0..=3600.0).contains(&self.arm_timeout_s) {
            return Err(format!("arm_timeout_s {} outside 5 .. 3600", self.arm_timeout_s));
        }
        if !(0.0..=1e11).contains(&self.xpdr_offset_hz.abs()) {
            return Err(format!("xpdr_offset_hz {}", self.xpdr_offset_hz));
        }
        if !(0.05..=10.0).contains(&self.gate_hang_s) {
            return Err(format!("gate_hang_s {} outside 0.05 .. 10", self.gate_hang_s));
        }
        self.tx.validate(self.band())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_in_band() {
        let c = NbTxCfg::default();
        c.validate().unwrap();
        assert_eq!(c.tx.rf_range(), (2_400_250_300.0, 2_400_252_700.0));
        assert_eq!(c.tx.tx_lo_hz(), 2_401_250_000.0);
    }

    #[test]
    fn band_check_per_mode() {
        let b = NbTxCfg::default().band();
        let mut t = NbTxConfig { freq_hz: 2_400_498_000.0, ..Default::default() };
        assert!(t.validate(b).unwrap_err().contains("within the narrowband uplink band"));
        t.mode = NbTxMode::Lsb;
        t.validate(b).unwrap();
        t.mode = NbTxMode::Cw;
        t.validate(b).unwrap();
        t.freq_hz = 2_400_000_100.0;
        assert!(t.validate(b).is_err());
        t.mode = NbTxMode::Ft8;
        t.ft8_audio_hz = 2900.0;
        t.freq_hz = 2_400_497_050.0;
        // 2900 + 8 x 6.25 above the dial: 2400.500000 MHz, inside
        t.validate(b).unwrap();
        t.mode = NbTxMode::Ft4;
        // FT4: 4 x 20.83 Hz: outside
        assert!(t.validate(b).is_err());
        t.mode = NbTxMode::TwoTone;
        t.validate(b).unwrap();
        assert!(NbTxConfig { offset_hz: 0.0, ..Default::default() }.validate(b).is_err());
        assert!(NbTxConfig { level_db: 1.0, ..Default::default() }.validate(b).is_err());
        assert!(NbTxConfig { cw_wpm: 70.0, ..Default::default() }.validate(b).is_err());
    }

    #[test]
    fn modes_parse() {
        let c: NbTxConfig = serde_json::from_value(serde_json::json!({"mode": "two_tone"})).unwrap();
        assert_eq!(c.mode, NbTxMode::TwoTone);
        assert!(serde_json::from_value::<NbTxConfig>(serde_json::json!({"mode": "am"})).is_err());
        assert!(NbTxMode::Ft4.gated() && !NbTxMode::Usb.gated());
    }
}
