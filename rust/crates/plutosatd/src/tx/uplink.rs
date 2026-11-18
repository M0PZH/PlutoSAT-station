//! The browser's media uplink (api.md section 7.3): the binary messages of
//! `/ws/tx`, the conversion of WebCodecs output to what the TS carries,
//! the capture clock -> mux clock mapping, and the bounded mux queue with
//! its drop policy (video up to the next key frame; audio only when the
//! queue is completely backed up).

use plutosat_dsp::mpegts::{opus_ts_au, Codec};
use std::collections::VecDeque;

/// Binary kinds of the uplink (client -> server).
pub const KIND_UP_VIDEO: u8 = 16;
pub const KIND_UP_AUDIO: u8 = 17;
/// Uplink header length (this version).
pub const UP_HDR: usize = 32;
pub const UP_FLAG_KEY: u8 = 1;

/// One uplink message.
#[derive(Debug, Clone, PartialEq)]
pub struct UpMsg<'a> {
    pub kind: u8,
    pub flags: u8,
    pub codec: u16,
    pub seq: u32,
    /// Capture time stamp, µs (the WebCodecs chunk timestamp: any clock of
    /// the client, the same for audio and video).
    pub capture_us: i64,
    /// Duration, µs (0 = unknown).
    pub duration_us: u32,
    pub payload: &'a [u8],
}

impl UpMsg<'_> {
    pub fn key(&self) -> bool {
        self.flags & UP_FLAG_KEY != 0
    }
}

/// Parse an uplink message (the common header of api.md 3.4 with the
/// uplink fields).
pub fn parse_up(b: &[u8]) -> Result<UpMsg<'_>, String> {
    if b.len() < 24 {
        return Err(format!("binary message of {} bytes: shorter than the header", b.len()));
    }
    if b[0] != 1 {
        return Err(format!("binary message version {}", b[0]));
    }
    let hl = u16::from_le_bytes([b[4], b[5]]) as usize;
    if hl < UP_HDR || hl > b.len() {
        return Err(format!("header length {hl} (at least {UP_HDR}, at most the message)"));
    }
    let kind = b[1];
    if kind != KIND_UP_VIDEO && kind != KIND_UP_AUDIO {
        return Err(format!("binary kind {kind} (16 video, 17 audio)"));
    }
    Ok(UpMsg {
        kind,
        flags: b[3],
        codec: u16::from_le_bytes([b[6], b[7]]),
        seq: u32::from_le_bytes(b[8..12].try_into().unwrap()),
        capture_us: i64::from_le_bytes(b[16..24].try_into().unwrap()),
        duration_us: u32::from_le_bytes(b[24..28].try_into().unwrap()),
        payload: &b[hl..],
    })
}

/// Build an uplink message (tests, the example client).
pub fn up_msg(kind: u8, codec: u16, seq: u32, key: bool, capture_us: i64, duration_us: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(UP_HDR + payload.len());
    v.extend_from_slice(&[1, kind, 0, if key { UP_FLAG_KEY } else { 0 }]);
    v.extend_from_slice(&(UP_HDR as u16).to_le_bytes());
    v.extend_from_slice(&codec.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&capture_us.to_le_bytes());
    v.extend_from_slice(&duration_us.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(payload);
    v
}

/// Standard base64 (with or without padding).
pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err("description: not base64".into()),
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

pub fn codec_of_name(s: &str) -> Option<Codec> {
    Some(match s {
        "h264" | "avc" => Codec::H264,
        "h265" | "hevc" => Codec::H265,
        "av1" => Codec::Av1,
        "opus" => Codec::Opus,
        "aac" => Codec::Aac,
        _ => return None,
    })
}

/// The codec of an uplink codec id (the ids of api.md 3.4).
pub fn codec_of_id(id: u16) -> Option<Codec> {
    Some(match id {
        1 => Codec::H264,
        2 => Codec::H265,
        3 => Codec::Av1,
        16 => Codec::Aac,
        19 => Codec::Opus,
        _ => return None,
    })
}

/// What the client declared (`tx.stream`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamDecl {
    pub video: Option<(Codec, Option<Vec<u8>>)>,
    /// codec, sample rate, channels, description
    pub audio: Option<(Codec, u32, u16, Option<Vec<u8>>)>,
}

impl StreamDecl {
    pub fn from_json(v: &serde_json::Value) -> Result<StreamDecl, String> {
        let desc = |o: &serde_json::Value| -> Result<Option<Vec<u8>>, String> {
            match o["description"].as_str() {
                Some(s) if !s.is_empty() => base64_decode(s).map(Some),
                _ => Ok(None),
            }
        };
        let video = match v.get("video") {
            Some(o) if o.is_object() => {
                let n = o["codec"].as_str().unwrap_or("");
                let c = codec_of_name(n).filter(|c| c.is_video()).ok_or_else(|| format!("video codec '{n}' (h264, h265, av1)"))?;
                Some((c, desc(o)?))
            }
            _ => None,
        };
        let audio = match v.get("audio") {
            Some(o) if o.is_object() => {
                let n = o["codec"].as_str().unwrap_or("");
                let c = codec_of_name(n).filter(|c| matches!(c, Codec::Opus | Codec::Aac)).ok_or_else(|| format!("audio codec '{n}' (opus, aac)"))?;
                let sr = o["sample_rate"].as_u64().unwrap_or(48000) as u32;
                let ch = o["channels"].as_u64().unwrap_or(2).clamp(1, 8) as u16;
                Some((c, sr, ch, desc(o)?))
            }
            _ => None,
        };
        Ok(StreamDecl { video, audio })
    }
}

fn is_annex_b(b: &[u8]) -> bool {
    b.starts_with(&[0, 0, 1]) || b.starts_with(&[0, 0, 0, 1])
}

/// Video access units -> what the TS carries: H.264 / H.265 in Annex B with
/// the parameter sets in band before key frames, AV1 temporal units that
/// start with a temporal delimiter (and the sequence header on key frames).
#[derive(Debug, Clone, Default)]
pub struct VideoConv {
    pub codec: Option<Codec>,
    /// NAL length size of length-prefixed input (avcC / hvcC).
    nal_len: usize,
    /// Parameter sets from the description, Annex B.
    params: Vec<u8>,
    /// AV1 config OBUs (the sequence header) from av1C.
    av1_seq: Vec<u8>,
}

fn push_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

impl VideoConv {
    pub fn new(codec: Codec, description: Option<&[u8]>) -> VideoConv {
        let mut c = VideoConv { codec: Some(codec), ..Default::default() };
        let Some(d) = description else { return c };
        match codec {
            Codec::H264 if d.len() >= 7 && d[0] == 1 => {
                c.nal_len = (d[4] & 3) as usize + 1;
                let mut p = 5;
                let nsps = (d[p] & 0x1F) as usize;
                p += 1;
                for k in 0..2 {
                    let n = if k == 0 { nsps } else { d.get(p).copied().unwrap_or(0) as usize };
                    if k == 1 {
                        p += 1;
                    }
                    for _ in 0..n {
                        let Some(l) = d.get(p..p + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return c };
                        let Some(nal) = d.get(p + 2..p + 2 + l) else { return c };
                        push_nal(&mut c.params, nal);
                        p += 2 + l;
                    }
                }
            }
            Codec::H265 if d.len() >= 23 && d[0] == 1 => {
                c.nal_len = (d[21] & 3) as usize + 1;
                let narr = d[22] as usize;
                let mut p = 23;
                for _ in 0..narr {
                    let Some(n) = d.get(p + 1..p + 3).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return c };
                    p += 3;
                    for _ in 0..n {
                        let Some(l) = d.get(p..p + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return c };
                        let Some(nal) = d.get(p + 2..p + 2 + l) else { return c };
                        push_nal(&mut c.params, nal);
                        p += 2 + l;
                    }
                }
            }
            Codec::Av1 if d.len() > 4 && d[0] & 0x80 != 0 => c.av1_seq = d[4..].to_vec(),
            _ => {}
        }
        c
    }

    /// Whether an Annex B H.264 / H.265 unit carries a parameter set.
    fn has_params(&self, au: &[u8]) -> bool {
        plutosat_dsp::mpegts::nal_units(au).iter().any(|&(s, _)| match self.codec {
            Some(Codec::H264) => matches!(au[s] & 0x1F, 7 | 8),
            Some(Codec::H265) => matches!((au[s] >> 1) & 0x3F, 32..=34),
            _ => false,
        })
    }

    pub fn convert(&self, au: &[u8], key: bool) -> Vec<u8> {
        match self.codec {
            Some(Codec::Av1) => {
                let mut out = Vec::with_capacity(au.len() + 2 + self.av1_seq.len());
                if !plutosat_dsp::mpegts::starts_with_temporal_delimiter(au) {
                    out.extend_from_slice(&[0x12, 0x00]);
                }
                // a key frame without its sequence header (OBU type 1)
                let has_seq = obu_types(au).contains(&1);
                if key && !has_seq && !self.av1_seq.is_empty() {
                    if plutosat_dsp::mpegts::starts_with_temporal_delimiter(au) {
                        out.extend_from_slice(&au[..2]);
                        out.extend_from_slice(&self.av1_seq);
                        out.extend_from_slice(&au[2..]);
                        return out;
                    }
                    out.extend_from_slice(&self.av1_seq);
                }
                out.extend_from_slice(au);
                out
            }
            Some(Codec::H264 | Codec::H265) => {
                let mut out = Vec::with_capacity(au.len() + self.params.len() + 16);
                let annexb = is_annex_b(au) || self.nal_len == 0;
                if key && !self.params.is_empty() && !(annexb && self.has_params(au)) {
                    out.extend_from_slice(&self.params);
                }
                if annexb {
                    out.extend_from_slice(au);
                } else {
                    let mut p = 0;
                    let n = self.nal_len;
                    while p + n <= au.len() {
                        let l = au[p..p + n].iter().fold(0usize, |a, &b| a << 8 | b as usize);
                        p += n;
                        if p + l > au.len() {
                            break;
                        }
                        push_nal(&mut out, &au[p..p + l]);
                        p += l;
                    }
                }
                out
            }
            _ => au.to_vec(),
        }
    }
}

/// OBU types of a low-overhead AV1 temporal unit (obu_has_size_field set).
fn obu_types(b: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    let mut p = 0;
    while p < b.len() {
        let h = b[p];
        v.push((h >> 3) & 0xF);
        let ext = h & 4 != 0;
        if h & 2 == 0 {
            break;
        }
        let mut q = p + 1 + ext as usize;
        let (mut size, mut shift) = (0usize, 0);
        loop {
            let Some(&x) = b.get(q) else { return v };
            q += 1;
            size |= ((x & 0x7F) as usize) << shift;
            shift += 7;
            if x & 0x80 == 0 || shift > 56 {
                break;
            }
        }
        p = q + size;
    }
    v
}

/// AAC: raw frames + AudioSpecificConfig -> ADTS.
fn adts(frame: &[u8], asc: &[u8]) -> Option<Vec<u8>> {
    if asc.len() < 2 {
        return None;
    }
    let aot = asc[0] >> 3;
    let sfi = ((asc[0] & 7) << 1) | (asc[1] >> 7);
    let ch = (asc[1] >> 3) & 0xF;
    let len = frame.len() + 7;
    if aot == 0 || aot > 4 || sfi > 12 || len > 0x1FFF {
        return None;
    }
    let mut h = vec![
        0xFF,
        0xF1,
        ((aot - 1) << 6) | (sfi << 2) | (ch >> 2),
        ((ch & 3) << 6) | (len >> 11) as u8,
        (len >> 3) as u8,
        ((len & 7) << 5) as u8 | 0x1F,
        0xFC,
    ];
    h.extend_from_slice(frame);
    Some(h)
}

/// A unit of the mux queue: a video access unit or an audio PES (several
/// frames).
#[derive(Debug, Clone)]
pub struct Item {
    pub video: bool,
    pub data: Vec<u8>,
    /// PTS = DTS on the mux clock, 90 kHz.
    pub pts90: u64,
    pub key: bool,
    pub arrival_us: i64,
}

/// Counters of the uplink.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct UpStats {
    pub video_in: u64,
    pub audio_in: u64,
    pub bytes_in: u64,
    pub video_accepted: u64,
    pub video_bytes: u64,
    pub audio_bytes: u64,
    /// Dropped because the queue was full (an overshoot).
    pub video_dropped: u64,
    /// Skipped while waiting for a key frame after a drop.
    pub video_skipped: u64,
    pub audio_dropped: u64,
    pub keyframe_requests: u64,
    /// Received while not on air (discarded).
    pub not_on_air: u64,
    /// Captured too long before the transmission began (discarded).
    pub stale: u64,
    pub bad: u64,
    pub clock_resets: u64,
    pub seq_gaps: u64,
}

/// Key frames (GOPs) the auto key-frame budget looks back over.
pub const KEY_WINDOW: usize = 4;
/// A GOP counts with at least this many other frames (a key frame forced
/// right after another one says little about the ratio).
const KEY_MIN_DELTAS: u32 = 5;

/// The sizes of the uplink's key frames against the frames between them
/// (api.md 7.4, the auto key-frame budget). Counted for every video access
/// unit from the controller, also while armed and when the queue drops it:
/// it measures the encoder, not the channel.
#[derive(Debug, Clone, Default)]
pub struct KeyStats {
    codec: Option<Codec>,
    /// The last key frame: capture time (client clock), bytes.
    last_key: Option<(i64, usize)>,
    deltas: u32,
    delta_bytes: u64,
    /// (ratio, fps) of the last [`KEY_WINDOW`] GOPs.
    samples: VecDeque<(f64, f64)>,
    pub key_frames: u64,
    pub last_key_bytes: usize,
    /// Mean size of the other frames of the last GOP (running while none
    /// is complete).
    pub delta_mean_bytes: f64,
}

impl KeyStats {
    /// One video access unit as the encoder made it.
    pub fn note(&mut self, codec: Option<Codec>, key: bool, bytes: usize, capture_us: i64) {
        if codec != self.codec {
            *self = KeyStats { codec, ..Default::default() };
        }
        if !key {
            self.deltas += 1;
            self.delta_bytes += bytes as u64;
            if self.samples.is_empty() {
                self.delta_mean_bytes = self.delta_bytes as f64 / self.deltas as f64;
            }
            return;
        }
        self.key_frames += 1;
        self.last_key_bytes = bytes;
        if let Some((t0, _)) = self.last_key {
            let dt = (capture_us - t0) as f64 / 1e6;
            if self.deltas >= KEY_MIN_DELTAS && dt > 0.0 && dt < 60.0 && self.delta_bytes > 0 {
                let mean = self.delta_bytes as f64 / self.deltas as f64;
                self.delta_mean_bytes = mean;
                // this key frame against the frames before it (the
                // encoder's steady state)
                self.samples.push_back((bytes as f64 / mean, (self.deltas + 1) as f64 / dt));
                while self.samples.len() > KEY_WINDOW {
                    self.samples.pop_front();
                }
            }
        }
        self.last_key = Some((capture_us, bytes));
        self.deltas = 0;
        self.delta_bytes = 0;
    }

    /// The window's measurement: the GOP with the largest key frame in
    /// time (ratio / fps); None before a complete GOP.
    pub fn measure(&self) -> Option<super::plan::KeyMeasure> {
        let best = self.samples.iter().copied().max_by(|a, b| (a.0 / a.1).total_cmp(&(b.0 / b.1)))?;
        Some(super::plan::KeyMeasure { ratio: best.0, fps: best.1, samples: self.samples.len() as u32 })
    }

    pub fn codec(&self) -> Option<Codec> {
        self.codec
    }

    pub fn json(&self) -> serde_json::Value {
        let m = self.measure();
        serde_json::json!({
            "ratio": m.map(|m| crate::util::round(m.ratio, 2)), "fps": m.map(|m| crate::util::round(m.fps, 2)),
            "samples": self.samples.len(), "key_frames": self.key_frames,
            "key_bytes": self.last_key_bytes, "delta_bytes": self.delta_mean_bytes.round(),
        })
    }
}

/// The mux clock: µs of daemon monotonic time -> 90 kHz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timeline {
    /// When the core was enabled (mux clock 0).
    pub t0_us: i64,
    /// DTS = capture + delay.
    pub delay_us: i64,
}

/// The uplink state shared by the WebSocket task (push) and the TX thread
/// (pop).
pub struct Uplink {
    pub decl: StreamDecl,
    /// +1 per `tx.stream` that changed the codecs (the TX thread rebuilds
    /// its muxer).
    pub decl_version: u64,
    video: Option<VideoConv>,
    timeline: Option<Timeline>,
    clock_off: Option<i64>,
    queue: VecDeque<Item>,
    queue_bytes: usize,
    /// Bytes waiting in the muxer (the TX thread sets it).
    pub mux_backlog: usize,
    /// The queue bound (bytes of channel time).
    pub limit_bytes: usize,
    /// Audio PES aggregation target, µs.
    pub audio_pes_us: i64,
    need_key: bool,
    stage: Vec<u8>,
    stage_pts: u64,
    stage_dur_us: i64,
    stage_arrival: i64,
    last_vpts: Option<u64>,
    last_apts: Option<u64>,
    last_seq: [Option<u32>; 2],
    key_request: bool,
    last_key_request_us: i64,
    pub stats: UpStats,
    /// The encoder's key frames (auto key-frame budget); kept across
    /// transmissions.
    pub keys: KeyStats,
}

impl Default for Uplink {
    fn default() -> Self {
        Self::new()
    }
}

/// Key-frame requests (`tx.keyframe`) at most this often (µs).
const KEY_REQUEST_MIN_US: i64 = 250_000;
/// The largest step down of the capture clock offset per access unit (µs).
const OFF_SLEW_US: i64 = 2000;
/// A jump of the client's clock beyond this restarts the mapping.
const OFF_RESET_US: i64 = 10_000_000;

impl Uplink {
    pub fn new() -> Uplink {
        Uplink {
            decl: StreamDecl::default(),
            decl_version: 0,
            video: None,
            timeline: None,
            clock_off: None,
            queue: VecDeque::new(),
            queue_bytes: 0,
            mux_backlog: 0,
            limit_bytes: 64 * 1024,
            audio_pes_us: 100_000,
            need_key: true,
            stage: Vec::new(),
            stage_pts: 0,
            stage_dur_us: 0,
            stage_arrival: 0,
            last_vpts: None,
            last_apts: None,
            last_seq: [None, None],
            key_request: false,
            last_key_request_us: i64::MIN / 2,
            stats: UpStats::default(),
            keys: KeyStats::default(),
        }
    }

    /// A `tx.stream` declaration.
    pub fn declare(&mut self, d: StreamDecl) {
        let codecs = |d: &StreamDecl| (d.video.as_ref().map(|v| v.0), d.audio.as_ref().map(|a| a.0));
        if codecs(&d) != codecs(&self.decl) {
            self.decl_version += 1;
        }
        self.video = d.video.as_ref().map(|(c, desc)| VideoConv::new(*c, desc.as_deref()));
        self.decl = d;
        self.need_key = true;
    }

    /// Start (Some) or end (None) a transmission: the mux clock and delay.
    /// Clears the queue.
    pub fn set_timeline(&mut self, t: Option<Timeline>) {
        self.timeline = t;
        self.queue.clear();
        self.queue_bytes = 0;
        self.stage.clear();
        self.stage_dur_us = 0;
        self.mux_backlog = 0;
        self.need_key = true;
        self.last_vpts = None;
        self.last_apts = None;
        if t.is_some() {
            // ask for a key frame: the transmission starts with one
            self.key_request = true;
        }
    }

    pub fn timeline(&self) -> Option<Timeline> {
        self.timeline
    }

    /// Queued bytes: the queue, the audio being gathered and the muxer's.
    pub fn backlog(&self) -> usize {
        self.queue_bytes + self.stage.len() + self.mux_backlog
    }

    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Whether a key-frame request is due (for the client), once.
    pub fn take_key_request(&mut self) -> bool {
        std::mem::take(&mut self.key_request)
    }

    fn request_key(&mut self, now_us: i64) {
        if now_us - self.last_key_request_us >= KEY_REQUEST_MIN_US {
            self.last_key_request_us = now_us;
            self.key_request = true;
            self.stats.keyframe_requests += 1;
        }
    }

    /// Capture time (client clock) -> daemon monotonic time: the offset is
    /// the smallest (arrival - capture) seen, followed down by at most 2 ms
    /// per access unit (the timeline stays smooth), restarted on a jump of
    /// the client's clock.
    fn map_capture(&mut self, capture_us: i64, now_us: i64) -> i64 {
        let d = now_us - capture_us;
        let off = match self.clock_off {
            None => d,
            Some(o) if (d - o).abs() > OFF_RESET_US => {
                self.stats.clock_resets += 1;
                self.last_vpts = None;
                self.last_apts = None;
                d
            }
            Some(o) if d < o => (o - OFF_SLEW_US).max(d),
            Some(o) => o,
        };
        self.clock_off = Some(off);
        capture_us + off
    }

    fn pts90(&self, mono_us: i64) -> Option<u64> {
        let t = self.timeline?;
        let us = mono_us - t.t0_us + t.delay_us;
        (us >= 0).then(|| (us as u64 * 9 / 100) & ((1 << 33) - 1))
    }

    /// One uplink message, received at `now_us` (daemon monotonic).
    pub fn push(&mut self, m: &UpMsg, now_us: i64) {
        let k = (m.kind == KIND_UP_AUDIO) as usize;
        if let Some(prev) = self.last_seq[k] {
            if m.seq != prev.wrapping_add(1) {
                self.stats.seq_gaps += 1;
            }
        }
        self.last_seq[k] = Some(m.seq);
        self.stats.bytes_in += m.payload.len() as u64;
        if m.kind == KIND_UP_VIDEO {
            self.stats.video_in += 1;
            let codec = codec_of_id(m.codec).or(self.decl.video.as_ref().map(|v| v.0));
            self.keys.note(codec, m.key(), m.payload.len(), m.capture_us);
        } else {
            self.stats.audio_in += 1;
        }
        if self.timeline.is_none() {
            self.stats.not_on_air += 1;
            return;
        }
        let mono = self.map_capture(m.capture_us, now_us);
        let Some(pts) = self.pts90(mono) else {
            self.stats.stale += 1;
            return;
        };
        if m.kind == KIND_UP_VIDEO {
            self.push_video(m, pts, now_us);
        } else {
            self.push_audio(m, pts, now_us);
        }
    }

    fn push_video(&mut self, m: &UpMsg, mut pts: u64, now_us: i64) {
        let Some(conv) = self.video.as_ref() else {
            self.stats.bad += 1;
            return;
        };
        if codec_of_id(m.codec).is_some_and(|c| Some(c) != conv.codec) {
            self.stats.bad += 1;
            return;
        }
        let key = m.key();
        if self.need_key && !key {
            self.stats.video_skipped += 1;
            // the queue has room for a key frame again: ask (again) for one.
            // The key frame asked for at the drop usually comes while the
            // queue is still full and is dropped too; without a new request
            // the skip lasted until the encoder's next periodic key frame
            // (up to the key frame interval, 2 s and more).
            if self.backlog() <= self.limit_bytes / 2 {
                self.request_key(now_us);
            }
            return;
        }
        let data = conv.convert(m.payload, key);
        let total = self.backlog();
        let lim = self.limit_bytes;
        let fits = total + data.len() <= lim || (key && total <= lim / 2);
        if !fits {
            self.stats.video_dropped += 1;
            self.need_key = true;
            self.request_key(now_us);
            return;
        }
        self.need_key = false;
        if let Some(l) = self.last_vpts {
            if pts <= l {
                pts = l + 1;
            }
        }
        self.last_vpts = Some(pts);
        self.stats.video_accepted += 1;
        self.stats.video_bytes += m.payload.len() as u64;
        self.queue_bytes += data.len();
        self.queue.push_back(Item { video: true, data, pts90: pts, key, arrival_us: now_us });
    }

    fn push_audio(&mut self, m: &UpMsg, pts: u64, now_us: i64) {
        let Some((codec, sr, _, desc)) = self.decl.audio.clone() else {
            self.stats.bad += 1;
            return;
        };
        if codec_of_id(m.codec).is_some_and(|c| c != codec) {
            self.stats.bad += 1;
            return;
        }
        let (frame, samples) = match codec {
            Codec::Opus => (opus_ts_au(m.payload), crate::media::opus_samples(m.payload) as i64),
            _ => {
                let f = if m.payload.len() >= 2 && m.payload[0] == 0xFF && m.payload[1] & 0xF0 == 0xF0 {
                    Some(m.payload.to_vec())
                } else {
                    desc.as_deref().and_then(|d| adts(m.payload, d))
                };
                let Some(f) = f else {
                    self.stats.bad += 1;
                    return;
                };
                (f, 1024)
            }
        };
        let rate = if codec == Codec::Opus { 48000 } else { sr.max(8000) as i64 };
        let dur = if m.duration_us > 0 { m.duration_us as i64 } else { samples * 1_000_000 / rate };
        if self.stage.is_empty() {
            let mut p = pts;
            if let Some(l) = self.last_apts {
                if p <= l {
                    p = l + 1;
                }
            }
            self.stage_pts = p;
            self.stage_arrival = now_us;
            self.stage_dur_us = 0;
        }
        self.stats.audio_bytes += m.payload.len() as u64;
        self.stage.extend_from_slice(&frame);
        self.stage_dur_us += dur;
        if self.stage_dur_us >= self.audio_pes_us {
            self.flush_audio(now_us);
        }
    }

    /// The gathered audio frames become one PES in the queue.
    fn flush_audio(&mut self, now_us: i64) {
        if self.stage.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.stage);
        // the PES of the last frames: its end is stage_dur later
        self.last_apts = Some(self.stage_pts + (self.stage_dur_us.max(0) as u64 * 9 / 100));
        let lim = self.limit_bytes;
        if self.backlog() + data.len() > 2 * lim {
            // completely backed up: video goes first
            let before = self.queue.len();
            self.queue.retain(|i| !i.video);
            let gone = before - self.queue.len();
            if gone > 0 {
                self.stats.video_dropped += gone as u64;
                self.need_key = true;
                self.request_key(now_us);
            }
            self.queue_bytes = self.queue.iter().map(|i| i.data.len()).sum();
            while self.backlog() + data.len() > 2 * lim {
                let Some(i) = self.queue.pop_front() else { break };
                self.queue_bytes -= i.data.len();
                self.stats.audio_dropped += 1;
            }
        }
        self.queue_bytes += data.len();
        self.queue.push_back(Item { video: false, data, pts90: self.stage_pts, key: true, arrival_us: self.stage_arrival });
    }

    /// The next unit for the muxer (gathered audio older than its target
    /// goes out even if incomplete).
    pub fn pop(&mut self, now_us: i64) -> Option<Item> {
        if !self.stage.is_empty() && now_us - self.stage_arrival >= self.audio_pes_us {
            self.flush_audio(now_us);
        }
        let i = self.queue.pop_front()?;
        self.queue_bytes -= i.data.len();
        Some(i)
    }

    /// Video / audio codecs for the muxer (declared, else the defaults).
    pub fn codecs(&self, video: Codec, audio: Codec) -> (Codec, Codec, u8) {
        (
            self.decl.video.as_ref().map(|v| v.0).unwrap_or(video),
            self.decl.audio.as_ref().map(|a| a.0).unwrap_or(audio),
            self.decl.audio.as_ref().map(|a| a.2 as u8).unwrap_or(2),
        )
    }
}

/// An elementary-stream unit of a recorded TS (tests, the example client).
#[derive(Debug, Clone)]
pub struct EsUnit {
    pub video: bool,
    pub codec: Codec,
    /// PTS, µs from the first unit of the file.
    pub t_us: i64,
    pub duration_us: u32,
    pub key: bool,
    /// Video: the access unit (Annex B / OBUs); audio: one Opus packet or
    /// one ADTS frame.
    pub data: Vec<u8>,
}

/// The video access units and single audio frames of a TS file (made by
/// ffmpeg, say), in DTS order: what a WebCodecs encoder would deliver.
pub fn units_from_ts(ts: &[u8]) -> Vec<EsUnit> {
    let mut d = plutosat_dsp::mpegts::Demux::new();
    let mut aus = Vec::new();
    for p in ts.chunks_exact(plutosat_dsp::TS_LEN) {
        d.push(p, &mut |a| aus.push(a));
    }
    d.flush(&mut |a| aus.push(a));
    let mut out = Vec::new();
    for au in aus {
        let Some(pts) = au.pts else { continue };
        if au.codec.is_video() {
            out.push(EsUnit { video: true, codec: au.codec, t_us: (au.dts.unwrap_or(pts) as i64) * 100 / 9, duration_us: 0, key: au.keyframe, data: au.data });
        } else if matches!(au.codec, Codec::Opus | Codec::Aac) {
            let mut info = crate::media::AudioInfo::default();
            let mut el = 0i64;
            for f in crate::media::split_audio(au.codec, &au.data, &mut info) {
                let sr = info.sample_rate.max(8000) as i64;
                out.push(EsUnit {
                    video: false,
                    codec: au.codec,
                    t_us: pts as i64 * 100 / 9 + el * 1_000_000 / sr,
                    duration_us: (f.samples as i64 * 1_000_000 / sr) as u32,
                    key: true,
                    data: au.data[f.start..f.end].to_vec(),
                });
                el += f.samples as i64;
            }
        }
    }
    out.sort_by_key(|u| u.t_us);
    if let Some(t0) = out.first().map(|u| u.t_us) {
        for u in out.iter_mut() {
            u.t_us -= t0;
        }
    }
    out
}

/// The uplink codec id of a codec (api.md 3.4 ids).
pub fn codec_id(c: Codec) -> u16 {
    crate::media::codec_id(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_air() -> Uplink {
        let mut u = Uplink::new();
        u.declare(StreamDecl { video: Some((Codec::H265, None)), audio: Some((Codec::Opus, 48000, 2, None)) });
        u.set_timeline(Some(Timeline { t0_us: 1_000_000, delay_us: 200_000 }));
        u.limit_bytes = 50_000;
        u.audio_pes_us = 60_000;
        u
    }

    fn v(seq: u32, key: bool, t: i64, n: usize) -> Vec<u8> {
        let mut au = vec![0, 0, 0, 1, if key { 0x26 } else { 0x02 }, 1];
        au.resize(n, 0x55);
        up_msg(KIND_UP_VIDEO, 2, seq, key, t, 40_000, &au)
    }

    #[test]
    fn layout_and_base64() {
        let m = up_msg(KIND_UP_AUDIO, 19, 7, false, -5, 20_000, b"xyz");
        let p = parse_up(&m).unwrap();
        assert_eq!((p.kind, p.codec, p.seq, p.capture_us, p.duration_us, p.payload), (17, 19, 7, -5, 20_000, &b"xyz"[..]));
        assert!(parse_up(&m[..20]).is_err());
        assert_eq!(base64_decode("AQIDBA==").unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(base64_decode("AQID").unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn pts_from_capture_and_delay() {
        let mut u = on_air();
        // client clock 0 = daemon 2 s; 30 ms uplink latency
        u.push(&parse_up(&v(0, true, 0, 1000)).unwrap(), 2_030_000);
        let i = u.pop(2_030_000).unwrap();
        // captured at daemon 2.03 s (the smallest latency seen so far) -> mux 1.03 s + 0.2 s
        assert_eq!(i.pts90, (1_030_000 + 200_000) * 9 / 100);
        // a faster unit pulls the offset down by at most 2 ms
        u.push(&parse_up(&v(1, false, 40_000, 1000)).unwrap(), 2_050_000);
        let j = u.pop(2_050_000).unwrap();
        assert_eq!(j.pts90 - i.pts90, (40_000 - 2_000) * 9 / 100);
    }

    #[test]
    fn overshoot_drops_video_to_the_next_key_frame() {
        let mut u = on_air();
        let mut t = 0;
        let now = |t: i64| 2_000_000 + t;
        for k in 0..20u32 {
            // 10 kB frames: the queue (not drained) passes 50 kB at frame 5
            u.push(&parse_up(&v(k, k == 0 || k == 12, t, 10_000)).unwrap(), now(t));
            t += 40_000;
        }
        assert_eq!(u.stats.video_accepted, 5);
        assert_eq!(u.stats.video_dropped, 2, "frame 5 and the key frame 12 (the queue is still full)");
        assert!(u.stats.video_skipped >= 12);
        assert!(u.take_key_request(), "a key frame was asked for");
        assert!(u.stats.keyframe_requests >= 1);
        // the queue drains; the next key frame is taken, then P frames again
        while u.pop(now(t)).is_some() {}
        u.push(&parse_up(&v(20, false, t, 1000)).unwrap(), now(t));
        assert_eq!(u.stats.video_accepted, 5, "P frame after a drop: skipped");
        u.push(&parse_up(&v(21, true, t + 40_000, 30_000)).unwrap(), now(t + 40_000));
        u.push(&parse_up(&v(22, false, t + 80_000, 1000)).unwrap(), now(t + 80_000));
        assert_eq!(u.stats.video_accepted, 7);
    }

    #[test]
    fn key_stats_measure_the_encoder() {
        let mut k = KeyStats::default();
        let h = Some(Codec::H265);
        // GOPs of 1 key (10 kB) + 24 P frames (1 kB) at 25 fps
        let mut t = 0i64;
        for g in 0..3 {
            k.note(h, true, 10_000 + g * 2000, t);
            t += 40_000;
            for _ in 0..24 {
                k.note(h, false, 1000, t);
                t += 40_000;
            }
        }
        assert!(k.measure().is_some());
        k.note(h, true, 30_000, t);
        let m = k.measure().unwrap();
        // the largest of the window: 30 kB against 1 kB
        assert_eq!((m.samples, m.ratio, m.fps), (3, 30.0, 25.0));
        // a key frame forced right after another one is no sample
        t += 40_000;
        k.note(h, false, 1000, t);
        k.note(h, true, 90_000, t + 40_000);
        assert_eq!(k.measure().unwrap().ratio, 30.0);
        assert_eq!(k.last_key_bytes, 90_000);
        // another codec: another encoder, start over
        k.note(Some(Codec::Av1), true, 5000, t);
        assert!(k.measure().is_none());
        assert_eq!(k.key_frames, 1);
    }

    #[test]
    fn skip_asks_again_for_a_key_frame_once_there_is_room() {
        let mut u = on_air();
        let now = |t: i64| 2_000_000 + t;
        // a key frame and P frames: the queue passes 50 kB, a P frame is dropped, a key frame asked for
        u.push(&parse_up(&v(0, true, 0, 30_000)).unwrap(), now(0));
        u.push(&parse_up(&v(1, false, 40_000, 15_000)).unwrap(), now(40_000));
        u.push(&parse_up(&v(2, false, 80_000, 10_000)).unwrap(), now(80_000));
        assert_eq!((u.stats.video_dropped, u.stats.keyframe_requests), (1, 1));
        assert!(u.take_key_request());
        // the key frame asked for comes while the queue is still full: dropped as well
        u.push(&parse_up(&v(3, true, 120_000, 30_000)).unwrap(), now(120_000));
        assert_eq!(u.stats.video_dropped, 2);
        // the muxer takes the first key frame: room again; the next skipped P frame asks once more
        assert!(u.pop(now(300_000)).unwrap().key);
        u.push(&parse_up(&v(4, false, 160_000, 1000)).unwrap(), now(340_000));
        assert_eq!(u.stats.video_skipped, 1);
        assert!(u.take_key_request(), "asked again once the queue has room");
        assert_eq!(u.stats.keyframe_requests, 2);
        // not more often than every 250 ms
        u.push(&parse_up(&v(5, false, 200_000, 1000)).unwrap(), now(480_000));
        assert!(!u.take_key_request());
        u.push(&parse_up(&v(6, false, 240_000, 1000)).unwrap(), now(600_000));
        assert!(u.take_key_request());
        // the key frame ends the skip
        u.push(&parse_up(&v(7, true, 280_000, 20_000)).unwrap(), now(640_000));
        u.push(&parse_up(&v(8, false, 320_000, 1000)).unwrap(), now(680_000));
        assert_eq!(u.stats.video_accepted, 4);
    }

    #[test]
    fn audio_gathered_and_never_dropped_for_video() {
        let mut u = on_air();
        let opus = [0xFC, 1, 2, 3, 4, 5, 6, 7]; // config 31: 20 ms
        for k in 0..6u32 {
            u.push(&parse_up(&up_msg(KIND_UP_AUDIO, 19, k, true, k as i64 * 20_000, 20_000, &opus)).unwrap(), 2_000_000 + k as i64 * 20_000);
        }
        // 60 ms per PES: two PES of three frames
        let a = u.pop(2_200_000).unwrap();
        assert!(!a.video && a.data.len() == 3 * (opus.len() + 3));
        assert_eq!(&a.data[..3], &[0x7F, 0xE0, 8]);
        assert!(u.pop(2_200_000).is_some());
        assert!(u.pop(2_200_000).is_none());
        // video fills the queue; audio still goes in
        for k in 0..10u32 {
            u.push(&parse_up(&v(k, k == 0, 200_000 + k as i64 * 40_000, 9_000)).unwrap(), 2_200_000 + k as i64 * 40_000);
        }
        for k in 6..12u32 {
            u.push(&parse_up(&up_msg(KIND_UP_AUDIO, 19, k, true, k as i64 * 20_000, 20_000, &opus)).unwrap(), 2_200_000 + k as i64 * 20_000);
        }
        assert_eq!(u.stats.audio_dropped, 0);
        let mut n_audio = 0;
        while let Some(i) = u.pop(3_000_000) {
            n_audio += !i.video as u32;
        }
        assert_eq!(n_audio, 2);
    }

    #[test]
    fn length_prefixed_to_annex_b() {
        // avcC: version 1, profile, compat, level, 0xFF (4-byte lengths), 1 SPS, 1 PPS
        let sps = [0x67, 0x42, 0xC0, 0x1E];
        let pps = [0x68, 0xCE, 0x3C, 0x80];
        let mut d = vec![1, 0x42, 0xC0, 0x1E, 0xFF, 0xE1, 0, 4];
        d.extend_from_slice(&sps);
        d.extend_from_slice(&[1, 0, 4]);
        d.extend_from_slice(&pps);
        let c = VideoConv::new(Codec::H264, Some(&d));
        let au = [0, 0, 0, 3, 0x65, 0x88, 0x80];
        let out = c.convert(&au, true);
        assert_eq!(out, [&[0, 0, 0, 1][..], &sps, &[0, 0, 0, 1], &pps, &[0, 0, 0, 1, 0x65, 0x88, 0x80]].concat());
        let out = c.convert(&[0, 0, 0, 2, 0x41, 0x9A], false);
        assert_eq!(out, [0, 0, 0, 1, 0x41, 0x9A]);
        // AV1: a temporal delimiter is added
        let a = VideoConv::new(Codec::Av1, None);
        assert_eq!(a.convert(&[0x32, 1, 0x10], false), [0x12, 0, 0x32, 1, 0x10]);
        // AAC raw + AudioSpecificConfig (AAC-LC 48 kHz stereo: 0x11 0x90)
        let f = adts(&[1, 2, 3], &[0x11, 0x90]).unwrap();
        let mut info = crate::media::AudioInfo::default();
        let fr = crate::media::split_adts(&f, &mut info);
        assert_eq!((fr.len(), info.sample_rate, info.channels), (1, 48000, 2));
    }
}
