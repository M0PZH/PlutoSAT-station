//! Per-client bounded send queue with the policies of api.md section 3.5.
//!
//! Media (video access units and audio frames of all watched slots) sit in
//! ONE deque in TS arrival order, so audio and video cannot drift apart:
//!
//! * video: past `video_max_bytes` / `video_max_ms` (PTS span) of a
//!   stream, its oldest video access units are removed up to its next
//!   queued key frame (whole GOPs); the audio between them stays, in
//!   order. With no key frame left all of that stream's video goes and new
//!   video is skipped until a key frame; the first video message after a
//!   drop gets the discontinuity flag,
//! * audio: capped separately (oldest frames removed, flag on the next),
//! * "latest" streams (status, constellation, spectrum): one queued message
//!   per stream, replaced by a newer one,
//! * control (JSON replies, events): FIFO up to `control_max`,
//! * real-time audio (narrowband audio of the client's session): its own
//!   bounded queue (oldest blocks dropped beyond its limit), sent before
//!   the media and "latest" streams so it never waits behind queued DATV
//!   video.
//!
//! Producers never block: a push is a short critical section.

use crate::proto::{with_flags, FLAG_DISCONT};
use axum::body::Bytes;
use axum::extract::ws::Message;
use std::collections::VecDeque;

/// 33-bit PTS distance `b - a` in 90 kHz units (negative if b is earlier).
pub fn pts_diff(a: u64, b: u64) -> i64 {
    let m = 1i64 << 33;
    let d = (b as i64 - a as i64).rem_euclid(m);
    if d >= m / 2 {
        d - m
    } else {
        d
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub video_max_bytes: usize,
    pub video_max_ms: f64,
    pub audio_max_bytes: usize,
    pub audio_max_ms: f64,
    pub control_max: usize,
}

impl From<&crate::config::WsCfg> for Limits {
    fn from(c: &crate::config::WsCfg) -> Self {
        Limits {
            video_max_bytes: c.video_max_bytes,
            video_max_ms: c.video_max_ms,
            audio_max_bytes: c.audio_max_bytes,
            audio_max_ms: c.audio_max_ms,
            control_max: c.control_max,
        }
    }
}

/// A media message as produced (shared by all clients).
#[derive(Debug, Clone)]
pub struct Media {
    pub msg: Bytes,
    pub key: bool,
    pub pts: Option<u64>,
    /// Stream identity (the slot).
    pub stream: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Video,
    Audio,
}

#[derive(Debug)]
struct Item {
    seq: u64,
    msg: Message,
    key: bool,
    pts: Option<u64>,
    bytes: usize,
    stream: u32,
    kind: Kind,
}

/// Counters of what was dropped for this client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct QueueStats {
    pub video_dropped: u64,
    pub audio_dropped: u64,
    pub latest_replaced: u64,
    pub control_dropped: u64,
    /// Discontinuities signalled (drop episodes).
    pub gaps: u64,
}

pub struct ClientQueue {
    lim: Limits,
    seq: u64,
    control: VecDeque<Item>,
    latest: Vec<(u32, Item)>,
    media: VecDeque<Item>,
    /// Real-time audio (narrowband), sent after control, before the rest.
    rt: VecDeque<Item>,
    /// Streams waiting for a video key frame.
    need_key: Vec<u32>,
    /// (stream, kind) whose next delivered message gets the discontinuity flag.
    gap: Vec<(u32, Kind)>,
    pub stats: QueueStats,
}

impl ClientQueue {
    pub fn new(lim: Limits) -> ClientQueue {
        ClientQueue {
            lim,
            seq: 0,
            control: VecDeque::new(),
            latest: Vec::new(),
            media: VecDeque::new(),
            rt: VecDeque::new(),
            need_key: Vec::new(),
            gap: Vec::new(),
            stats: QueueStats::default(),
        }
    }

    fn item(&mut self, msg: Message, key: bool, pts: Option<u64>, stream: u32, kind: Kind) -> Item {
        self.seq += 1;
        let bytes = match &msg {
            Message::Binary(b) => b.len(),
            Message::Text(t) => t.len(),
            _ => 0,
        };
        Item { seq: self.seq, msg, key, pts, bytes, stream, kind }
    }

    /// Bytes queued (all classes).
    pub fn bytes(&self) -> usize {
        self.media.iter().map(|i| i.bytes).sum::<usize>()
            + self.rt.iter().map(|i| i.bytes).sum::<usize>()
            + self.control.iter().map(|i| i.bytes).sum::<usize>()
            + self.latest.iter().map(|i| i.1.bytes).sum::<usize>()
    }

    pub fn len(&self) -> usize {
        self.control.len() + self.latest.len() + self.media.len() + self.rt.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push_control(&mut self, msg: Message) {
        let it = self.item(msg, false, None, 0, Kind::Audio);
        self.control.push_back(it);
        while self.control.len() > self.lim.control_max.max(1) {
            self.control.pop_front();
            self.stats.control_dropped += 1;
        }
    }

    /// Keep only the newest message of stream `key`.
    pub fn push_latest(&mut self, key: u32, msg: Message) {
        let it = self.item(msg, false, None, key, Kind::Audio);
        if let Some(e) = self.latest.iter_mut().find(|e| e.0 == key) {
            e.1 = it;
            self.stats.latest_replaced += 1;
        } else {
            self.latest.push((key, it));
        }
    }

    fn mark_gap(&mut self, stream: u32, kind: Kind) {
        if !self.gap.contains(&(stream, kind)) {
            self.gap.push((stream, kind));
        }
    }

    /// (count, bytes, PTS span in ms) of one kind of one stream.
    fn class(&self, stream: u32, kind: Kind) -> (usize, usize, f64) {
        let (mut n, mut b, mut first, mut last) = (0, 0, None, None);
        for i in self.media.iter().filter(|i| i.stream == stream && i.kind == kind) {
            n += 1;
            b += i.bytes;
            if let Some(p) = i.pts {
                first.get_or_insert(p);
                last = Some(p);
            }
        }
        let span = match (first, last) {
            (Some(a), Some(z)) => pts_diff(a, z).max(0) as f64 / 90.0,
            _ => 0.0,
        };
        (n, b, span)
    }

    /// Remove the oldest media item of a stream and kind.
    fn remove_first(&mut self, stream: u32, kind: Kind) -> Option<Item> {
        let p = self.media.iter().position(|i| i.stream == stream && i.kind == kind)?;
        self.media.remove(p)
    }

    /// Drop pending video of a stream and wait for its next key frame
    /// (on subscribe, or when the stream restarts).
    pub fn reset_video(&mut self, stream: u32) {
        let before = self.media.len();
        self.media.retain(|i| !(i.stream == stream && i.kind == Kind::Video));
        self.stats.video_dropped += (before - self.media.len()) as u64;
        if !self.need_key.contains(&stream) {
            self.need_key.push(stream);
        }
        // the first video message after this starts a new timeline
        self.mark_gap(stream, Kind::Video);
    }

    /// The next audio message of a stream starts a new timeline (subscribe).
    pub fn reset_audio(&mut self, stream: u32) {
        self.mark_gap(stream, Kind::Audio);
    }

    pub fn push_video(&mut self, m: Media) {
        if let Some(p) = self.need_key.iter().position(|s| *s == m.stream) {
            if !m.key {
                self.stats.video_dropped += 1;
                return;
            }
            self.need_key.remove(p);
        }
        let it = self.item(Message::Binary(m.msg), m.key, m.pts, m.stream, Kind::Video);
        self.media.push_back(it);
        let lim = self.lim;
        let mut dropped = 0u64;
        loop {
            let (n, b, span) = self.class(m.stream, Kind::Video);
            if n <= 1 || (b <= lim.video_max_bytes && span <= lim.video_max_ms) {
                break;
            }
            // the oldest GOP: the first video item, then up to the next key frame
            self.remove_first(m.stream, Kind::Video);
            dropped += 1;
            loop {
                let next = self.media.iter().position(|i| i.stream == m.stream && i.kind == Kind::Video);
                match next {
                    Some(p) if !self.media[p].key => {
                        self.media.remove(p);
                        dropped += 1;
                    }
                    Some(_) => break,
                    None => {
                        // no key frame queued (the newest frame went too): wait for one
                        self.need_key.push(m.stream);
                        break;
                    }
                }
            }
            if self.need_key.contains(&m.stream) {
                break;
            }
        }
        if dropped > 0 {
            self.stats.video_dropped += dropped;
            self.stats.gaps += 1;
            self.mark_gap(m.stream, Kind::Video);
        }
    }

    pub fn push_audio(&mut self, m: Media) {
        let (b, ms) = (self.lim.audio_max_bytes, self.lim.audio_max_ms);
        self.push_audio_capped(m, b, ms);
    }

    /// Audio with its own limits (narrowband audio: ~200 ms, real time).
    pub fn push_audio_capped(&mut self, m: Media, max_bytes: usize, max_ms: f64) {
        let it = self.item(Message::Binary(m.msg), true, m.pts, m.stream, Kind::Audio);
        self.media.push_back(it);
        let mut dropped = 0;
        loop {
            let (n, b, span) = self.class(m.stream, Kind::Audio);
            if n <= 1 || (b <= max_bytes && span <= max_ms) {
                break;
            }
            self.remove_first(m.stream, Kind::Audio);
            dropped += 1;
        }
        if dropped > 0 {
            self.stats.audio_dropped += dropped;
            self.stats.gaps += 1;
            self.mark_gap(m.stream, Kind::Audio);
        }
    }

    /// Real-time audio (narrowband audio of the client's session) in its own
    /// queue: beyond `max_bytes` / `max_ms` (PTS span) the oldest blocks
    /// are dropped and the next one gets the discontinuity (gap) flag.
    pub fn push_rt_audio(&mut self, m: Media, max_bytes: usize, max_ms: f64) {
        let it = self.item(Message::Binary(m.msg), true, m.pts, m.stream, Kind::Audio);
        self.rt.push_back(it);
        let mut dropped = 0;
        loop {
            let mine = self.rt.iter().filter(|i| i.stream == m.stream);
            let (mut n, mut b, mut first, mut last) = (0, 0, None, None);
            for i in mine {
                n += 1;
                b += i.bytes;
                if let Some(p) = i.pts {
                    first.get_or_insert(p);
                    last = Some(p);
                }
            }
            let span = match (first, last) {
                (Some(a), Some(z)) => pts_diff(a, z).max(0) as f64 / 90.0,
                _ => 0.0,
            };
            if n <= 1 || (b <= max_bytes && span <= max_ms) {
                break;
            }
            let p = self.rt.iter().position(|i| i.stream == m.stream).unwrap();
            self.rt.remove(p);
            dropped += 1;
        }
        if dropped > 0 {
            self.stats.audio_dropped += dropped;
            self.stats.gaps += 1;
            self.mark_gap(m.stream, Kind::Audio);
        }
    }

    fn flagged(&mut self, i: Item) -> Message {
        if let Some(p) = self.gap.iter().position(|g| *g == (i.stream, i.kind)) {
            self.gap.remove(p);
            if let Message::Binary(b) = &i.msg {
                return Message::Binary(Bytes::from(with_flags(b, FLAG_DISCONT)));
            }
        }
        i.msg
    }

    /// The next message to send: control first, then real-time audio, then
    /// the rest in production order.
    pub fn pop(&mut self) -> Option<Message> {
        if let Some(i) = self.control.pop_front() {
            return Some(i.msg);
        }
        if let Some(i) = self.rt.pop_front() {
            return Some(self.flagged(i));
        }
        let l = self.latest.iter().enumerate().min_by_key(|(_, e)| e.1.seq).map(|(k, e)| (k, e.1.seq));
        let m = self.media.front().map(|i| i.seq);
        match (l, m) {
            (None, None) => None,
            (Some((k, ls)), m) if m.is_none_or(|ms| ls < ms) => Some(self.latest.remove(k).1.msg),
            _ => {
                let i = self.media.pop_front().unwrap();
                Some(self.flagged(i))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{audio, video, Header, FLAG_KEY, KIND_AUDIO, KIND_VIDEO};

    fn lim() -> Limits {
        Limits { video_max_bytes: 10_000, video_max_ms: 1000.0, audio_max_bytes: 2000, audio_max_ms: 500.0, control_max: 4 }
    }

    /// Frame n of a 25 fps stream with a key frame every `gop`, `size` bytes.
    fn vf(n: u64, gop: u64, size: usize) -> Media {
        let key = n.is_multiple_of(gop);
        let pts = n * 3600;
        Media { msg: Bytes::from(video(0, 1, n as u32, 256, key, Some(pts), None, None, 0, 1, &vec![0u8; size])), key, pts: Some(pts), stream: 0 }
    }

    fn af(n: u64, size: usize) -> Media {
        let pts = n * 1920;
        Media { msg: Bytes::from(audio(0, 16, n as u32, 257, Some(pts), None, 0, 48000, 2, 1024, 1, &vec![0u8; size])), key: true, pts: Some(pts), stream: 0 }
    }

    fn drain(q: &mut ClientQueue) -> Vec<Header> {
        let mut v = vec![];
        while let Some(m) = q.pop() {
            if let Message::Binary(b) = m {
                v.push(Header::parse(&b).unwrap());
            }
        }
        v
    }

    #[test]
    fn video_drops_oldest_gop_to_next_key() {
        let mut q = ClientQueue::new(lim());
        // 12 frames of 1000 bytes, GOP 5: over 10 kB at frame 10
        for n in 0..12 {
            q.push_video(vf(n, 5, 1000));
        }
        let h = drain(&mut q);
        let seqs: Vec<u32> = h.iter().map(|h| h.seq).collect();
        assert_eq!(seqs, (5..12).collect::<Vec<_>>(), "the first GOP (0..4) went");
        assert_eq!(q.stats.video_dropped, 5);
        assert_eq!(q.stats.gaps, 1);
        assert!(h[0].flags & FLAG_KEY != 0);
        assert!(h[0].flags & FLAG_DISCONT != 0, "discontinuity on the first frame after the drop");
        assert!(h[1..].iter().all(|h| h.flags & FLAG_DISCONT == 0));
    }

    #[test]
    fn video_without_queued_key_waits_for_next_key() {
        let mut q = ClientQueue::new(lim());
        for n in 0..12 {
            q.push_video(vf(n, 100, 1000));
        }
        assert!(q.media.is_empty());
        assert_eq!(q.stats.video_dropped, 12);
        q.push_video(vf(12, 100, 10)); // not key: skipped
        assert!(q.is_empty());
        q.push_video(vf(100, 100, 10)); // key
        q.push_video(vf(101, 100, 10));
        let h = drain(&mut q);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].seq, 100);
        assert!(h[0].flags & FLAG_DISCONT != 0);
    }

    #[test]
    fn video_span_limit() {
        let mut q = ClientQueue::new(lim());
        for n in 0..40 {
            q.push_video(vf(n, 10, 10));
        }
        let h = drain(&mut q);
        assert!(h[0].seq.is_multiple_of(10) && h[0].flags & FLAG_DISCONT != 0);
        let span = (h.last().unwrap().ts - h[0].ts) as f64 / 90.0;
        assert!(span <= 1000.0, "{span}");
    }

    #[test]
    fn interleaved_order_kept_and_audio_untouched_by_video_drops() {
        let mut q = ClientQueue { lim: Limits { audio_max_bytes: 1 << 20, audio_max_ms: 1e6, ..lim() }, ..ClientQueue::new(lim()) };
        // TS arrival order: per video frame (40 ms) about two audio frames (21.3 ms)
        let mut order = vec![];
        let mut a = 0u64;
        for n in 0..30u64 {
            q.push_video(vf(n, 10, 500));
            order.push((KIND_VIDEO, n));
            while a * 1920 < (n + 1) * 3600 {
                q.push_audio(af(a, 100));
                order.push((KIND_AUDIO, a));
                a += 1;
            }
        }
        let h = drain(&mut q);
        let got: Vec<(u8, u64)> = h.iter().map(|h| (h.kind, h.seq as u64)).collect();
        // every audio frame is there, in order
        let audio: Vec<u64> = got.iter().filter(|g| g.0 == KIND_AUDIO).map(|g| g.1).collect();
        assert_eq!(audio, (0..a).collect::<Vec<_>>());
        assert_eq!(q.stats.audio_dropped, 0);
        assert!(q.stats.video_dropped > 0);
        // the delivered sequence is a subsequence of the arrival order
        let mut it = order.iter();
        for g in &got {
            assert!(it.any(|o| o == g), "{g:?} out of order");
        }
        // video resumes at a key frame with the flag
        let v0 = h.iter().find(|h| h.kind == KIND_VIDEO).unwrap();
        assert!(v0.flags & FLAG_KEY != 0 && v0.flags & FLAG_DISCONT != 0);
    }

    #[test]
    fn audio_capped() {
        let mut q = ClientQueue::new(lim());
        for n in 0..30u64 {
            q.push_audio(af(n, 44));
        }
        // 100 bytes per message (56 + 44), 2000 bytes max -> 20 frames
        assert_eq!(q.class(0, Kind::Audio).0, 20);
        assert_eq!(q.stats.audio_dropped, 10);
        let h = drain(&mut q);
        assert!(h[0].flags & FLAG_DISCONT != 0);
        assert_eq!(h[0].seq, 10);
    }

    #[test]
    fn nb_audio_drops_oldest_beyond_200_ms() {
        use crate::proto::{nb_audio, KIND_NB_AUDIO};
        let mut q = ClientQueue::new(lim());
        // 30 ms blocks (360 samples at 12 kHz), PTS = counter x 7.5 (90 kHz)
        for n in 0..20u64 {
            let c = n * 360;
            let m = Media { msg: Bytes::from(nb_audio(1, n as u32, c, 3, 12000, 0, n == 0, &[0; 360])), key: true, pts: Some(c * 15 / 2), stream: 0x101 };
            q.push_rt_audio(m, 1 << 20, 200.0);
        }
        let h = drain(&mut q);
        assert!(h.iter().all(|h| h.kind == KIND_NB_AUDIO));
        // span of the queued blocks <= 200 ms: 7 blocks (180 ms)
        assert_eq!(h.len(), 7);
        assert_eq!(q.stats.audio_dropped, 13);
        assert_eq!(h[0].seq, 13, "the newest kept");
        assert_eq!(h[0].ts, 13 * 360, "sample counter shows the gap");
        assert!(h[0].flags & FLAG_DISCONT != 0, "gap flag after the drop");
        assert!(h[1..].iter().all(|h| h.flags & FLAG_DISCONT == 0));
    }

    #[test]
    fn nb_audio_does_not_wait_behind_video() {
        use crate::proto::{nb_audio, KIND_NB_AUDIO};
        let mut q = ClientQueue::new(Limits { video_max_bytes: 1 << 24, video_max_ms: 1e9, ..lim() });
        // a slow link: 40 video frames (1.6 s, 400 kB) queued, then NB audio
        for n in 0..40 {
            q.push_video(vf(n, 25, 10_000));
        }
        let m = Media { msg: Bytes::from(nb_audio(0, 0, 0, 1, 12000, 0, true, &[0; 360])), key: true, pts: Some(0), stream: 0x100 };
        q.push_rt_audio(m, 1 << 20, 200.0);
        let h = drain(&mut q);
        assert_eq!(h[0].kind, KIND_NB_AUDIO, "real-time audio goes first");
        assert_eq!(h.iter().filter(|h| h.kind == KIND_VIDEO).count(), 40, "the video is untouched");
    }

    #[test]
    fn latest_and_control_and_order() {
        let mut q = ClientQueue::new(lim());
        q.push_latest(1, Message::Text("s1".into()));
        q.push_video(vf(0, 5, 1));
        q.push_latest(1, Message::Text("s2".into()));
        for i in 0..6 {
            q.push_control(Message::Text(format!("c{i}").into()));
        }
        assert_eq!(q.stats.control_dropped, 2);
        let mut out = vec![];
        while let Some(m) = q.pop() {
            out.push(match m {
                Message::Text(t) => t.to_string(),
                Message::Binary(_) => "v".into(),
                _ => "?".into(),
            });
        }
        assert_eq!(out, ["c2", "c3", "c4", "c5", "v", "s2"]);
        assert_eq!(q.stats.latest_replaced, 1);
    }

    #[test]
    fn pts_wrap() {
        assert_eq!(pts_diff((1 << 33) - 10, 5), 15);
        assert_eq!(pts_diff(5, (1 << 33) - 10), -15);
    }
}
