//! The transmission plan: what the channel carries for a symbol rate and
//! MODCOD (TS capacity, PSI / PCR / PES overhead), the muxer's intervals,
//! the delays, and the bit rate the browser's video encoder should aim at
//! (api.md section 7.4).

use crate::config::{tx_sym_rate, TxConfig};
use crate::util::round;
use plutosat_dsp::modcod::{ts_bitrate, Modcod, DUMMY_PLFRAME_SYMBOLS};
use plutosat_dsp::mpegts::{psi_period, Codec};
use plutosat_dsp::TS_LEN;
use serde_json::{json, Value};

/// TS packet bits.
const PKT_BITS: f64 = (TS_LEN * 8) as f64;
/// PSI tables (PAT, PMT, SDT), one packet each.
const PSI_PACKETS: f64 = 3.0;
/// Share of the capacity the PSI may take before its interval grows.
const PSI_SHARE: f64 = 0.05;
/// The longest PAT / PMT interval (TR 101 290 1.3 / 1.5: 0.5 s) and SDT
/// interval (3.2: 2 s), seconds.
const PAT_PMT_MAX_S: f64 = 0.5;
const SDT_MAX_S: f64 = 2.0;
/// The key-frame budget before a measurement (auto mode), H.264 / H.265:
/// the key frame, in average frames at the target rate, that the delay
/// covers. Browsers' hardware realtime H.264 / H.265 encoders make key
/// frames of about 8-20 average frames (software AV1 and the test encoder
/// 3.5-4.6); with fewer, every frame for a few hundred ms after a key frame
/// leaves the muxer late (standard receivers stutter) and the mux queue
/// runs near its bound.
pub const KEYFRAME_FRAMES: f64 = 14.0;
/// The same for AV1 (software encoders: 3.5-4.6 average frames).
pub const KEYFRAME_FRAMES_AV1: f64 = 5.0;
/// The default of `keyframe_ms` (manual mode).
pub const KEYFRAME_MS: f64 = 500.0;
/// Auto mode: the measured key / other frame ratio times this margin ...
pub const KEY_MARGIN: f64 = 1.2;
/// ... within these bounds (average frames at the target rate).
pub const KEY_FRAMES_MIN: f64 = 3.0;
pub const KEY_FRAMES_MAX: f64 = 40.0;
/// The mux queue bound is at least this many key-frame budgets (a key
/// frame and the frames behind it fit).
pub const QUEUE_KEY_FACTOR: f64 = 1.25;
/// The default of `queue_max_ms` (the mux queue bound, channel time).
pub const QUEUE_MAX_MS: f64 = 800.0;
/// PES header with a PTS (bytes) and the average stuffing of the last TS
/// packet of a PES (half a packet's payload).
const PES_HDR: f64 = 14.0;
const PES_STUFF: f64 = 92.0;
/// Audio payload per PES the aggregation aims at (bytes): the stuffing of
/// the last packet then costs about 15 %.
const AUDIO_PES_TARGET: f64 = 500.0;

/// One row of the default TX video table (the plan's recommendation; the
/// front end shows it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    /// Symbol rate the row was made for (the standard QO-100 rate).
    pub sym_rate: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub keyint_s: f64,
    pub opus_bps: f64,
}

/// The default table (QPSK 2/3, pilots off). 1.5 MS/s is not in the plan's
/// table: it takes the 2 MS/s picture (capacity 1.98 Mbit/s).
pub const TABLE: [Row; 9] = [
    Row { sym_rate: 2_000_000.0, width: 1280, height: 720, fps: 25.0, keyint_s: 2.0, opus_bps: 32000.0 },
    Row { sym_rate: 1_500_000.0, width: 1280, height: 720, fps: 25.0, keyint_s: 2.0, opus_bps: 32000.0 },
    Row { sym_rate: 1_000_000.0, width: 960, height: 540, fps: 25.0, keyint_s: 2.0, opus_bps: 32000.0 },
    Row { sym_rate: 500_000.0, width: 640, height: 360, fps: 25.0, keyint_s: 2.0, opus_bps: 32000.0 },
    Row { sym_rate: 333_000.0, width: 640, height: 360, fps: 20.0, keyint_s: 2.0, opus_bps: 24000.0 },
    Row { sym_rate: 250_000.0, width: 640, height: 360, fps: 15.0, keyint_s: 3.0, opus_bps: 24000.0 },
    Row { sym_rate: 125_000.0, width: 426, height: 240, fps: 15.0, keyint_s: 3.0, opus_bps: 16000.0 },
    Row { sym_rate: 66_000.0, width: 426, height: 240, fps: 10.0, keyint_s: 4.0, opus_bps: 12000.0 },
    Row { sym_rate: 33_000.0, width: 320, height: 180, fps: 8.0, keyint_s: 4.0, opus_bps: 8000.0 },
];

/// The table's MODCOD (its capacity column).
pub fn table_modcod() -> Modcod {
    Modcod::from_index(5).unwrap()
}

/// The table's "TS capacity" figure: Kbch x Rs / PLFRAME symbols (QPSK
/// 2/3: 43040 / 32490 = 1.3247 bit per symbol); the exact TS rate
/// ([`capacity`]) is 0.19 % lower (the 80 BBHEADER bits per frame; short
/// frames: 0.75 % for QPSK 2/3).
pub fn table_capacity(modcod: Modcod, pilots: bool, sym_rate: f64) -> f64 {
    sym_rate * modcod.kbch() as f64 / modcod.plframe_symbols(pilots) as f64
}

/// The TS bit rate the channel carries: (Kbch - 80) x Rs / PLFRAME symbols.
pub fn capacity(modcod: Modcod, pilots: bool, sym_rate: f64) -> f64 {
    ts_bitrate(modcod, pilots, sym_rate)
}

/// The recommended row for a TS capacity: the largest row whose capacity
/// (at the table's MODCOD and its exact rate) fits.
pub fn row_for(capacity_bps: f64, fs: f64) -> Row {
    for r in TABLE {
        let sr = tx_sym_rate(r.sym_rate, fs).map(|x| x.1).unwrap_or(r.sym_rate);
        if capacity(table_modcod(), false, sr) <= capacity_bps * 1.01 {
            return r;
        }
    }
    TABLE[TABLE.len() - 1]
}

/// Opus frame duration to recommend (ms): longer frames at low rates (less
/// per-frame overhead).
pub fn opus_frame_ms(capacity_bps: f64) -> f64 {
    if capacity_bps >= 600e3 {
        20.0
    } else if capacity_bps >= 300e3 {
        40.0
    } else {
        60.0
    }
}

/// A measurement of the uplink's key frames (auto mode): the largest
/// recent key frame / mean other frame ratio, and the frame rate the
/// encoder ran at then.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyMeasure {
    pub ratio: f64,
    pub fps: f64,
    /// Key frames (GOPs) in the window.
    pub samples: u32,
}

/// The key-frame budget a plan is made with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyBudget {
    /// auto, before a measurement: average frames at the target rate.
    Default(f64),
    /// auto: from the measurement.
    Measured(KeyMeasure),
    /// manual: ms of air time.
    Manual(f64),
}

impl KeyBudget {
    /// The budget of a configuration: manual, or auto with the measurement
    /// if there is one (`video`: the codec actually declared).
    pub fn for_config(c: &TxConfig, video: Option<Codec>, m: Option<KeyMeasure>) -> KeyBudget {
        if c.keyframe_mode == "manual" {
            return KeyBudget::Manual(c.keyframe_ms);
        }
        if let Some(m) = m.filter(|m| m.ratio > 0.0 && m.fps > 0.0) {
            return KeyBudget::Measured(m);
        }
        if c.keyframe_frames > 0.0 {
            return KeyBudget::Default(c.keyframe_frames);
        }
        let av1 = match video {
            Some(v) => v == Codec::Av1,
            None => c.video_codec == "av1",
        };
        KeyBudget::Default(if av1 { KEYFRAME_FRAMES_AV1 } else { KEYFRAME_FRAMES })
    }

    pub fn source(&self) -> &'static str {
        match self {
            KeyBudget::Default(_) => "default",
            KeyBudget::Measured(_) => "measured",
            KeyBudget::Manual(_) => "manual",
        }
    }

    pub fn measurement(&self) -> Option<KeyMeasure> {
        match self {
            KeyBudget::Measured(m) => Some(*m),
            _ => None,
        }
    }

    /// Average frames at the target rate (`fps`) for a measurement.
    pub fn measured_frames(m: &KeyMeasure, fps: f64) -> f64 {
        let f = m.fps.clamp(fps / 8.0, fps * 4.0);
        (m.ratio * KEY_MARGIN * fps / f).clamp(KEY_FRAMES_MIN, KEY_FRAMES_MAX)
    }
}

/// Everything derived from a configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub sym_rate: f64,
    pub sps: u32,
    pub modcod: Modcod,
    pub pilots: bool,
    pub frame_s: f64,
    pub dummy_frame_s: f64,
    pub capacity_bps: f64,
    pub table_capacity_bps: f64,
    /// PAT / PMT interval.
    pub psi_interval_ms: f64,
    /// SDT interval: a multiple of the PAT / PMT interval.
    pub sdt_interval_ms: f64,
    pub pcr_interval_ms: f64,
    /// BBFRAMEs that may wait for air (at least 2).
    pub max_queued: u32,
    /// Audio frames are gathered into PES of about this duration.
    pub audio_pes_ms: f64,
    /// The key-frame budget: the air time of a key frame of
    /// `keyframe_frames` average frames at the video encoder's target, in
    /// the channel left for video.
    pub keyframe_ms: f64,
    pub keyframe_frames: f64,
    pub key_budget: KeyBudget,
    /// The decoder delay in force (DTS = capture + delay).
    pub delay_ms: f64,
    /// The mux queue bound in force: the larger of `queue_max_ms` and 1.25
    /// key-frame budgets, + 2 frames.
    pub queue_max_ms: f64,
    pub audio_bps: f64,
    pub audio_codec: String,
    pub psi_bps: f64,
    pub pcr_bps: f64,
    pub audio_ts_bps: f64,
    pub video_pes_bps: f64,
    pub margin: f64,
    /// Target bit rate of the video encoder (elementary stream).
    pub video_bps: f64,
    pub row: Row,
    pub opus_frame_ms: f64,
}

impl Plan {
    /// The plan with the configuration's budget before a measurement.
    pub fn new(c: &TxConfig, fs: f64) -> Result<Plan, String> {
        Plan::build(c, fs, KeyBudget::for_config(c, None, None))
    }

    pub fn build(c: &TxConfig, fs: f64, kb: KeyBudget) -> Result<Plan, String> {
        let (sps, sr) = tx_sym_rate(c.sym_rate, fs)?;
        let m = c.modcod();
        let cap = capacity(m, c.pilots, sr);
        let frame_s = m.plframe_symbols(c.pilots) as f64 / sr;
        let row = row_for(cap, fs);
        // the tables together at 5 % of the capacity, between 100 ms and
        // the limits: PAT / PMT at most every 0.5 s, the SDT then with
        // every k-th of them, at most every 2 s
        let share_s = PSI_PACKETS * PKT_BITS / (PSI_SHARE * cap);
        let psi_s = share_s.clamp(0.1, PAT_PMT_MAX_S);
        let sdt_s = psi_s * (share_s.min(SDT_MAX_S) / psi_s - 1e-9).ceil().max(1.0);
        let pcr_s = (3.0 * PKT_BITS / cap).max(0.03);
        let max_queued = ((c.inflight_ms / 1e3 / frame_s).ceil() as u32).max(2);
        // inherent: the queued frames, the frame being built and the wait
        // for it (a first estimate, for the audio PES length)
        let inherent_ms = (max_queued as f64 + 2.0) * frame_s * 1e3 + 50.0;
        let base_delay = c.mux_delay_ms.max(inherent_ms);
        let audio_bps = if c.audio_bps > 0.0 { c.audio_bps } else { row.opus_bps };
        // audio PES of ~500 bytes payload (the last packet's stuffing then
        // costs ~15 %); at higher capacities the stuffing matters less than
        // the delay: shorter PES
        let pes_cap = if cap >= 600e3 {
            40.0
        } else if cap >= 300e3 {
            100.0
        } else {
            500.0
        };
        let audio_pes_ms = ((AUDIO_PES_TARGET * 8.0 / audio_bps) * 1e3).clamp(20.0, pes_cap).min((base_delay / 2.0).max(40.0));
        let pes_s = audio_pes_ms / 1e3;
        let frame_hdr = if c.audio_codec == "opus" { 3.0 } else { 0.0 };
        let opus_ms = opus_frame_ms(cap);
        let frames_per_s = if c.audio_codec == "opus" { 1e3 / opus_ms } else { 48000.0 / 1024.0 };
        let audio_ts_bps = (audio_bps / 8.0 + frame_hdr * frames_per_s + (PES_HDR + PES_STUFF) / pes_s) * 8.0 * 188.0 / 184.0;
        // what the muxer sends: a repetition a packet earlier than the
        // interval (a PCR may delay it)
        let psi_act_s = psi_period(psi_s * 1e3, cap) as f64 * PKT_BITS / cap;
        let psi_bps = 2.0 * PKT_BITS / psi_act_s + PKT_BITS / (psi_act_s * (sdt_s / psi_s).round());
        let pcr_bps = 8.0 * 8.0 / pcr_s;
        let video_pes_bps = (PES_HDR + PES_STUFF) * 8.0 * row.fps * 188.0 / 184.0;
        let avail = (cap - psi_bps - pcr_bps - audio_ts_bps) * (1.0 - c.rate_margin) - video_pes_bps;
        let video_bps = (avail * 184.0 / 188.0).max(0.0);
        // The delay (DTS - capture) covers, for every access unit: the
        // BBFRAMEs built ahead of the air (max_queued), the wait in the
        // uplink queue for the next frame to be built (the muxer takes a
        // frame's worth at a time), the frame's worth of PES ahead of it in
        // the muxer at what the channel has for media (less PSI and PCR),
        // 50 ms of slack (uplink jitter, the thread's polling); then the
        // larger of an audio PES (its gathering and air time) and a key
        // frame's air time in what the channel has for video (audio and PSI
        // with earlier DTS go between).
        let media_ch = (cap - psi_bps - pcr_bps).max(1.0);
        let video_ch = (media_ch - audio_ts_bps).max(1.0);
        let ahead_ms = ((max_queued as f64 + 1.0) * frame_s + frame_s * cap / media_ch) * 1e3 + 50.0;
        let pes_bits = audio_ts_bps * pes_s;
        let audio_ms = audio_pes_ms + pes_bits / media_ch * 1e3;
        // one average frame at the target, in the video share
        let avg_frame_ms = video_bps / row.fps / video_ch * 1e3;
        let (keyframe_frames, keyframe_ms) = match kb {
            KeyBudget::Default(f) => (f, f * avg_frame_ms),
            KeyBudget::Measured(m) => {
                let f = KeyBudget::measured_frames(&m, row.fps);
                (f, f * avg_frame_ms)
            }
            KeyBudget::Manual(ms) => (if avg_frame_ms > 0.0 { ms / avg_frame_ms } else { 0.0 }, ms),
        };
        let delay_ms = c.mux_delay_ms.max(ahead_ms + audio_ms.max(keyframe_ms));
        Ok(Plan {
            sym_rate: sr,
            sps,
            modcod: m,
            pilots: c.pilots,
            frame_s,
            dummy_frame_s: DUMMY_PLFRAME_SYMBOLS as f64 / sr,
            capacity_bps: cap,
            table_capacity_bps: table_capacity(m, c.pilots, sr),
            psi_interval_ms: psi_s * 1e3,
            sdt_interval_ms: sdt_s * 1e3,
            pcr_interval_ms: pcr_s * 1e3,
            max_queued,
            audio_pes_ms,
            keyframe_ms,
            keyframe_frames,
            key_budget: kb,
            delay_ms,
            // the muxer takes data a frame at a time: the queue swings by a
            // frame and the muxer holds one; the bound is on top of that
            queue_max_ms: c.queue_max_ms.max(QUEUE_KEY_FACTOR * keyframe_ms) + 2.0 * frame_s * 1e3,
            audio_bps,
            audio_codec: c.audio_codec.clone(),
            psi_bps,
            pcr_bps,
            audio_ts_bps,
            video_pes_bps,
            margin: c.rate_margin,
            video_bps,
            row,
            opus_frame_ms: opus_ms,
        })
    }

    /// The key-frame budget (`mux.keyframe`, 7.4).
    pub fn keyframe_json(&self) -> Value {
        let m = self.key_budget.measurement();
        json!({
            "mode": if matches!(self.key_budget, KeyBudget::Manual(_)) { "manual" } else { "auto" },
            "source": self.key_budget.source(),
            "frames": round(self.keyframe_frames, 2), "ms": round(self.keyframe_ms, 1),
            "ratio": m.map(|m| round(m.ratio, 2)), "fps": m.map(|m| round(m.fps, 2)), "samples": m.map(|m| m.samples),
        })
    }

    /// Bytes per second of TS.
    pub fn capacity_bytes(&self) -> f64 {
        self.capacity_bps / 8.0
    }

    pub fn json(&self) -> Value {
        json!({
            "sym_rate": round(self.sym_rate, 3),
            "sps": self.sps,
            "modcod": self.modcod.name(),
            "pilots": self.pilots,
            "short": self.modcod.short(),
            "frame_ms": round(self.frame_s * 1e3, 3),
            "ts_capacity_bps": self.capacity_bps.round(),
            "table_capacity_bps": self.table_capacity_bps.round(),
            "video_bps": self.video_bps.floor(),
            "audio_bps": self.audio_bps,
            "audio_codec": self.audio_codec,
            "overhead": {
                "psi_bps": self.psi_bps.round(), "pcr_bps": self.pcr_bps.round(),
                "audio_ts_bps": self.audio_ts_bps.round(), "video_pes_bps": self.video_pes_bps.round(),
                "ts_header_pct": round(4.0 / 188.0 * 100.0, 2), "margin": self.margin,
            },
            "mux": {
                "psi_interval_ms": round(self.psi_interval_ms, 1), "sdt_interval_ms": round(self.sdt_interval_ms, 1),
                "pcr_interval_ms": round(self.pcr_interval_ms, 1),
                "audio_pes_ms": round(self.audio_pes_ms, 1), "keyframe_ms": round(self.keyframe_ms, 1), "delay_ms": round(self.delay_ms, 1),
                "queue_max_ms": round(self.queue_max_ms, 1), "max_queued_frames": self.max_queued,
                "keyframe": self.keyframe_json(),
            },
            "recommended": {
                "width": self.row.width, "height": self.row.height, "fps": self.row.fps,
                "keyint_s": self.row.keyint_s, "keyint_frames": (self.row.keyint_s * self.row.fps).round(),
                "opus_bps": self.row.opus_bps, "opus_frame_ms": self.opus_frame_ms,
                "table_row_sym_rate": self.row.sym_rate,
            },
        })
    }
}

/// The table for every standard rate at a MODCOD / pilots (the front end's
/// dropdown).
pub fn table_json(base: &TxConfig, fs: f64) -> Value {
    let rows: Vec<Value> = crate::config::TX_SYM_RATES
        .iter()
        .rev()
        .filter_map(|&sr| {
            let c = TxConfig { sym_rate: sr, ..base.clone() };
            Plan::new(&c, fs).ok().map(|p| {
                let mut v = p.json();
                v["sym_rate_config"] = json!(sr);
                v
            })
        })
        .collect();
    Value::Array(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_capacity_is_qpsk_2_3() {
        // the plan's figures: 2.65 M, 1.32 M, 662 k, 441 k, 331 k, 166 k, 88 k, 44 k
        // at the nominal rates of the table (333 k, 66.7 k, 33.3 k)
        let want = [(2e6, 2.65e6, 0.005e6), (1e6, 1.32e6, 0.005e6), (500e3, 662e3, 0.5e3), (333000.0, 441e3, 0.5e3), (250e3, 331e3, 0.5e3), (125e3, 166e3, 0.5e3), (66700.0, 88e3, 0.5e3), (33300.0, 44e3, 0.5e3)];
        for (sr, cap, tol) in want {
            let t = table_capacity(table_modcod(), false, sr);
            assert!((t - cap).abs() <= tol, "{sr}: {t}");
            let exact = tx_sym_rate(sr, 12e6).unwrap().1;
            // the exact TS rate is the table figure less the BBHEADER
            let c = capacity(table_modcod(), false, exact);
            assert!((1.0 - c / table_capacity(table_modcod(), false, exact) - 80.0 / 43040.0).abs() < 1e-12);
        }
        assert_eq!(row_for(capacity(table_modcod(), false, 333333.3), 12e6).fps, 20.0);
        assert_eq!(row_for(1e3, 12e6).width, 320);
        assert_eq!(row_for(capacity(table_modcod(), false, 2e6), 12e6).width, 1280);
        // QPSK 1/4 at 2 MS/s: 0.98 Mbit/s -> the 500 kS/s picture
        assert_eq!(row_for(capacity(Modcod::from_index(0).unwrap(), false, 2e6), 12e6).width, 640);
    }

    #[test]
    fn targets() {
        let fs = 12e6;
        let mut c = TxConfig { sym_rate: 2e6, ..Default::default() };
        let p = Plan::new(&c, fs).unwrap();
        assert_eq!(p.psi_interval_ms, 100.0);
        assert_eq!(p.pcr_interval_ms, 30.0);
        assert!(p.video_bps > 2.3e6 && p.video_bps < 2.45e6, "{}", p.video_bps);
        assert_eq!(p.max_queued, 4);
        assert_eq!(p.audio_pes_ms, 40.0);
        assert_eq!(p.sdt_interval_ms, 100.0);
        // 14 average frames of 25 fps at ~92 % of the video channel: 516 ms
        assert!((p.keyframe_ms - 516.0).abs() < 0.5, "{}", p.keyframe_ms);
        // 4 frames ahead + the wait (16.2 ms each) + a frame of PES + 50 ms + the key frame
        assert!((p.delay_ms - 663.8).abs() < 0.5, "{}", p.delay_ms);
        // without the key frame term: the audio PES (~190 ms), under mux_delay_ms
        let p0 = Plan::new(&TxConfig { keyframe_mode: "manual".into(), keyframe_ms: 0.0, ..c.clone() }, fs).unwrap();
        assert_eq!(p0.delay_ms, 200.0, "the configured floor");
        c.sym_rate = 33000.0;
        let p = Plan::new(&c, fs).unwrap();
        assert_eq!(p.sps, 364);
        // TR 101 290: PAT / PMT within 0.5 s, the SDT within 2 s
        assert_eq!(p.psi_interval_ms, 500.0);
        assert_eq!(p.sdt_interval_ms, 2000.0);
        // 2 PAT / PMT packets every 13 packets (448.5 ms), the SDT with every 4th
        assert!((p.psi_bps - 1504.0 * (2.0 / 0.4485 + 1.0 / 1.794)).abs() < 5.0, "{}", p.psi_bps);
        assert!(p.pcr_interval_ms > 100.0 && p.pcr_interval_ms < 110.0, "{}", p.pcr_interval_ms);
        assert_eq!(p.audio_bps, 8000.0);
        assert_eq!(p.audio_pes_ms, 500.0);
        assert!(p.delay_ms > 5300.0 && p.delay_ms < 5400.0, "4 frames of ~1 s, the key frame: {}", p.delay_ms);
        assert!(p.video_bps > 15e3 && p.video_bps < 25e3, "{}", p.video_bps);
        for sr in crate::config::TX_SYM_RATES {
            let p = Plan::new(&TxConfig { sym_rate: sr, ..Default::default() }, fs).unwrap();
            assert!(p.psi_interval_ms <= 500.0 && p.sdt_interval_ms <= 2000.0 && p.sdt_interval_ms >= p.psi_interval_ms, "{sr}");
            assert!(p.video_bps > 0.3 * p.capacity_bps, "{sr}: {}", p.video_bps);
            assert!(p.video_bps + p.audio_bps < p.capacity_bps);
        }
        assert_eq!(table_json(&TxConfig::default(), fs).as_array().unwrap().len(), 9);
    }

    #[test]
    fn key_budget() {
        let fs = 12e6;
        let c = TxConfig { sym_rate: 1e6, ..Default::default() };
        // auto before a measurement: by codec, or keyframe_frames
        assert_eq!(KeyBudget::for_config(&c, None, None), KeyBudget::Default(14.0));
        assert_eq!(KeyBudget::for_config(&c, Some(Codec::Av1), None), KeyBudget::Default(5.0));
        assert_eq!(KeyBudget::for_config(&TxConfig { video_codec: "av1".into(), ..c.clone() }, None, None), KeyBudget::Default(5.0));
        assert_eq!(KeyBudget::for_config(&TxConfig { keyframe_frames: 9.0, ..c.clone() }, Some(Codec::Av1), None), KeyBudget::Default(9.0));
        // measured: ratio x 1.2, scaled to the plan's frame rate, within 3 .. 40
        let m = KeyMeasure { ratio: 10.0, fps: 25.0, samples: 4 };
        let p = Plan::build(&c, fs, KeyBudget::for_config(&c, None, Some(m))).unwrap();
        assert_eq!(p.key_budget.source(), "measured");
        assert!((p.keyframe_frames - 12.0).abs() < 1e-9);
        let d = Plan::build(&c, fs, KeyBudget::Default(12.0)).unwrap();
        assert!((p.keyframe_ms - d.keyframe_ms).abs() < 1e-9 && p.delay_ms == d.delay_ms);
        // an encoder at half the frame rate: twice the frames' worth
        let half = KeyMeasure { fps: 12.5, ..m };
        assert!((KeyBudget::measured_frames(&half, 25.0) - 24.0).abs() < 1e-9);
        assert_eq!(KeyBudget::measured_frames(&KeyMeasure { ratio: 1.0, ..m }, 25.0), KEY_FRAMES_MIN);
        assert_eq!(KeyBudget::measured_frames(&KeyMeasure { ratio: 100.0, ..m }, 25.0), KEY_FRAMES_MAX);
        // manual: the ms as given; a measurement does not matter
        let man = TxConfig { keyframe_mode: "manual".into(), keyframe_ms: 750.0, ..c.clone() };
        let p = Plan::build(&man, fs, KeyBudget::for_config(&man, None, Some(m))).unwrap();
        assert_eq!(p.keyframe_ms, 750.0);
        assert_eq!(p.key_budget, KeyBudget::Manual(750.0));
        // the queue bound holds 1.25 budgets (+ 2 frames)
        assert!((p.queue_max_ms - (937.5 + 2.0 * p.frame_s * 1e3)).abs() < 1e-9, "{}", p.queue_max_ms);
        let v = p.json();
        assert_eq!(v["mux"]["keyframe"]["mode"], "manual");
        assert_eq!(v["mux"]["keyframe"]["ms"], 750.0);
    }
}
