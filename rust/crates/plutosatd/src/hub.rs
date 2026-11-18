//! Fan-out of the live streams to the WebSocket clients: each client has
//! its subscriptions and one [`ClientQueue`]; producers (the receiver and
//! spectrum threads, the API) push without blocking, the client's writer
//! task drains its queue.

use crate::auth::Role;
use crate::proto::SpecFormat;
use crate::queue::{ClientQueue, Limits, Media, QueueStats};
use axum::body::Bytes;
use axum::extract::ws::Message;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::Notify;

/// RX slots in the API.
pub const SLOTS: u8 = 2;
/// "Latest only" queue key of the narrowband meter.
pub const NB_METER_KEY: u32 = 0x500;
/// Media stream id of narrowband audio of channel c: NB_AUDIO_STREAM + c.
pub const NB_AUDIO_STREAM: u32 = 0x100;
/// TX slots in the API.
pub const TX_SLOTS: u8 = 1;
/// Source byte / media stream id of the TX preview of slot n: TX_SOURCE + n.
pub const TX_SOURCE: u8 = 0x80;
/// "Latest only" key of `tx.status` on an uplink connection.
pub const TX_STATUS_KEY: u32 = 0x610;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Status(u8),
    Constellation(u8),
    Video(u8),
    Audio(u8),
    Spectrum,
    /// The narrowband overview (nbiq channel 4).
    NbSpectrum,
    /// A zoom on the client's own narrowband channel.
    NbZoom,
    Radio,
    Events,
    /// The TX slot's status.
    TxStatus(u8),
    /// The preview of what the TX slot sends (its TS demultiplexed).
    TxVideo(u8),
    TxAudio(u8),
    /// The background FT8 / FT4 decoder's decodes.
    Ft8,
    /// The beacon lock's status (`beacon.status`, once a second).
    Beacon,
    /// The background recorder: its status and overs.
    Recorder,
}

impl Stream {
    pub fn name(&self) -> String {
        match self {
            Stream::Status(n) => format!("rx{n}.status"),
            Stream::Constellation(n) => format!("rx{n}.constellation"),
            Stream::Video(n) => format!("rx{n}.video"),
            Stream::Audio(n) => format!("rx{n}.audio"),
            Stream::Spectrum => "spectrum".into(),
            Stream::NbSpectrum => "nb.spectrum".into(),
            Stream::NbZoom => "nb.zoom".into(),
            Stream::Radio => "radio".into(),
            Stream::Events => "events".into(),
            Stream::TxStatus(n) => format!("tx{n}.status"),
            Stream::TxVideo(n) => format!("tx{n}.video"),
            Stream::TxAudio(n) => format!("tx{n}.audio"),
            Stream::Ft8 => "ft8".into(),
            Stream::Beacon => "beacon".into(),
            Stream::Recorder => "recorder".into(),
        }
    }

    /// The media stream id in the client queue (video / audio streams).
    pub fn media_id(&self) -> u32 {
        match self {
            Stream::Video(n) | Stream::Audio(n) => *n as u32,
            Stream::TxVideo(n) | Stream::TxAudio(n) => (TX_SOURCE + n) as u32,
            _ => 0xFFFF,
        }
    }

    pub fn parse(s: &str) -> Option<Stream> {
        match s {
            "spectrum" => return Some(Stream::Spectrum),
            "nb.spectrum" => return Some(Stream::NbSpectrum),
            "nb.zoom" => return Some(Stream::NbZoom),
            "radio" => return Some(Stream::Radio),
            "events" => return Some(Stream::Events),
            "ft8" => return Some(Stream::Ft8),
            "beacon" => return Some(Stream::Beacon),
            "recorder" => return Some(Stream::Recorder),
            _ => {}
        }
        if let Some(rest) = s.strip_prefix("tx") {
            let (n, kind) = rest.split_once('.')?;
            let n: u8 = n.parse().ok()?;
            if n >= TX_SLOTS {
                return None;
            }
            return Some(match kind {
                "status" => Stream::TxStatus(n),
                "video" => Stream::TxVideo(n),
                "audio" => Stream::TxAudio(n),
                _ => return None,
            });
        }
        let rest = s.strip_prefix("rx")?;
        let (n, kind) = rest.split_once('.')?;
        let n: u8 = n.parse().ok()?;
        if n >= SLOTS {
            return None;
        }
        Some(match kind {
            "status" => Stream::Status(n),
            "constellation" => Stream::Constellation(n),
            "video" => Stream::Video(n),
            "audio" => Stream::Audio(n),
            _ => return None,
        })
    }

    /// Key of a "latest only" stream in the client queue.
    pub fn latest_key(&self) -> u32 {
        match self {
            Stream::Status(n) => 0x100 | *n as u32,
            Stream::Constellation(n) => 0x200 | *n as u32,
            Stream::Spectrum => 0x300,
            Stream::NbSpectrum => 0x301,
            Stream::NbZoom => 0x302,
            Stream::TxStatus(n) => 0x600 | *n as u32,
            Stream::Beacon => 0x700,
            _ => 0x400,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpecOpts {
    pub bins: usize,
    pub fmt: SpecFormat,
}

impl Default for SpecOpts {
    fn default() -> Self {
        SpecOpts { bins: 4096, fmt: SpecFormat::F32 }
    }
}

pub struct Client {
    pub id: u64,
    pub role: Role,
    /// The login session token the connection was opened with.
    pub token: Option<String>,
    subs: Mutex<Vec<Stream>>,
    spec: Mutex<Vec<(Stream, SpecOpts)>>,
    queue: Mutex<ClientQueue>,
    notify: Notify,
    pub closed: AtomicBool,
    /// An uplink connection (`/ws/tx`): no broadcasts.
    pub uplink: bool,
}

impl Client {
    pub fn subscribe(&self, s: Stream) {
        let mut v = self.subs.lock().unwrap();
        if !v.contains(&s) {
            v.push(s);
            match s {
                // start at the next key frame, flagged as a new timeline
                Stream::Video(_) | Stream::TxVideo(_) => self.queue.lock().unwrap().reset_video(s.media_id()),
                Stream::Audio(_) | Stream::TxAudio(_) => self.queue.lock().unwrap().reset_audio(s.media_id()),
                _ => {}
            }
        }
    }

    pub fn unsubscribe(&self, s: Stream) {
        self.subs.lock().unwrap().retain(|x| *x != s);
    }

    pub fn subscriptions(&self) -> Vec<Stream> {
        self.subs.lock().unwrap().clone()
    }

    pub fn is_subscribed(&self, s: Stream) -> bool {
        self.subs.lock().unwrap().contains(&s)
    }

    /// Bins / format of one spectrum stream.
    pub fn set_spec_opts(&self, s: Stream, o: SpecOpts) {
        let mut v = self.spec.lock().unwrap();
        v.retain(|x| x.0 != s);
        v.push((s, o));
    }

    pub fn spec_opts(&self, s: Stream) -> SpecOpts {
        self.spec.lock().unwrap().iter().find(|x| x.0 == s).map(|x| x.1).unwrap_or_default()
    }

    /// Narrowband audio: the client's real-time audio queue (own limits,
    /// sent before DATV media).
    pub fn push_nb_audio(&self, m: Media, max_bytes: usize, max_ms: f64) {
        self.with_queue(|q| q.push_rt_audio(m, max_bytes, max_ms));
    }

    /// Newest-only message under a raw key.
    pub fn send_latest_key(&self, key: u32, msg: Message) {
        self.with_queue(|q| q.push_latest(key, msg));
    }

    fn with_queue(&self, f: impl FnOnce(&mut ClientQueue)) {
        f(&mut self.queue.lock().unwrap());
        self.notify.notify_one();
    }

    /// Queue a control message (JSON reply, event) for this client.
    pub fn send_control(&self, msg: Message) {
        self.with_queue(|q| q.push_control(msg));
    }

    pub fn send_latest(&self, s: Stream, msg: Message) {
        self.with_queue(|q| q.push_latest(s.latest_key(), msg));
    }

    /// Wait for the next message to send (None once closed).
    pub async fn next(&self) -> Option<Message> {
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(m) = self.queue.lock().unwrap().pop() {
                return Some(m);
            }
            self.notify.notified().await;
        }
    }

    /// The next queued message without waiting.
    pub fn try_next(&self) -> Option<Message> {
        self.queue.lock().unwrap().pop()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    pub fn queue_info(&self) -> (usize, QueueStats) {
        let q = self.queue.lock().unwrap();
        (q.bytes(), q.stats)
    }
}

pub struct Hub {
    clients: RwLock<Vec<Arc<Client>>>,
    limits: Limits,
    next_id: AtomicU64,
}

impl Hub {
    pub fn new(limits: Limits) -> Hub {
        Hub { clients: RwLock::new(Vec::new()), limits, next_id: AtomicU64::new(1) }
    }

    pub fn add(&self, role: Role, token: Option<String>) -> Arc<Client> {
        self.add_kind(role, token, false)
    }

    /// A client; `uplink`: a `/ws/tx` connection (gets no broadcasts).
    pub fn add_kind(&self, role: Role, token: Option<String>, uplink: bool) -> Arc<Client> {
        let c = Arc::new(Client {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            role,
            token,
            subs: Mutex::new(Vec::new()),
            spec: Mutex::new(Vec::new()),
            queue: Mutex::new(ClientQueue::new(self.limits)),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
            uplink,
        });
        self.clients.write().unwrap().push(c.clone());
        c
    }

    pub fn remove(&self, id: u64) {
        self.clients.write().unwrap().retain(|c| {
            if c.id == id {
                c.close();
            }
            c.id != id
        });
    }

    pub fn clients(&self) -> usize {
        self.clients.read().unwrap().len()
    }

    pub fn get(&self, id: u64) -> Option<Arc<Client>> {
        self.clients.read().unwrap().iter().find(|c| c.id == id).cloned()
    }

    /// Clients subscribed to a stream.
    pub fn count(&self, s: Stream) -> usize {
        self.clients.read().unwrap().iter().filter(|c| c.is_subscribed(s)).count()
    }

    /// Per client: id, role, queued bytes, drop counters.
    pub fn client_stats(&self) -> Vec<serde_json::Value> {
        self.clients
            .read()
            .unwrap()
            .iter()
            .map(|c| {
                let (bytes, st) = c.queue_info();
                serde_json::json!({"id": c.id, "role": c.role.as_str(), "queued_bytes": bytes,
                    "streams": c.subscriptions().iter().map(|s| s.name()).collect::<Vec<_>>(), "queue": st})
            })
            .collect()
    }

    /// Close every client (shutdown).
    pub fn close_all(&self) {
        for c in self.clients.read().unwrap().iter() {
            c.close();
        }
    }

    pub fn subscribed(&self, s: Stream) -> bool {
        self.clients.read().unwrap().iter().any(|c| c.is_subscribed(s))
    }

    fn each(&self, s: Stream, mut f: impl FnMut(&Client)) {
        for c in self.clients.read().unwrap().iter() {
            if c.is_subscribed(s) {
                f(c);
            }
        }
    }

    /// Newest-only message of a stream (status, constellation).
    pub fn publish_latest(&self, s: Stream, msg: Message) {
        self.each(s, |c| c.send_latest(s, msg.clone()));
    }

    /// A control message to the subscribers of any of `streams` (once each).
    pub fn publish_control(&self, streams: &[Stream], msg: Message) {
        for c in self.clients.read().unwrap().iter() {
            if streams.iter().any(|s| c.is_subscribed(*s)) {
                c.send_control(msg.clone());
            }
        }
    }

    /// A control message to every client (not the uplink connections).
    pub fn broadcast(&self, msg: Message) {
        for c in self.clients.read().unwrap().iter() {
            if !c.uplink {
                c.send_control(msg.clone());
            }
        }
    }

    pub fn publish_video(&self, slot: u8, m: Media) {
        self.publish_media(Stream::Video(slot), m);
    }

    pub fn publish_audio(&self, slot: u8, m: Media) {
        self.publish_media(Stream::Audio(slot), m);
    }

    /// A video / audio message of stream `s` (rxN / txN video or audio).
    pub fn publish_media(&self, s: Stream, m: Media) {
        let video = matches!(s, Stream::Video(_) | Stream::TxVideo(_));
        self.each(s, |c| c.with_queue(|q| if video { q.push_video(m.clone()) } else { q.push_audio(m.clone()) }));
    }

    /// A spectrum frame of stream `s`, encoded once per distinct client
    /// option set.
    pub fn publish_spectrum(&self, s: Stream, encode: impl Fn(SpecOpts) -> Vec<u8>) {
        let mut cache: HashMap<SpecOpts, Bytes> = HashMap::new();
        self.each(s, |c| {
            let o = c.spec_opts(s);
            let b = cache.entry(o).or_insert_with(|| Bytes::from(encode(o))).clone();
            c.send_latest(s, Message::Binary(b));
        });
    }

    /// A spectrum frame of stream `s` to one client (if subscribed).
    pub fn publish_spectrum_to(&self, client: u64, s: Stream, encode: impl Fn(SpecOpts) -> Vec<u8>) {
        if let Some(c) = self.get(client) {
            if c.is_subscribed(s) {
                let o = c.spec_opts(s);
                c.send_latest(s, Message::Binary(Bytes::from(encode(o))));
            }
        }
    }

    /// An `event` message to everyone (and the log).
    pub fn event(&self, level: &str, source: &str, message: &str) {
        match level {
            "error" => tracing::error!(source, "{message}"),
            "warn" => tracing::warn!(source, "{message}"),
            _ => tracing::info!(source, "{message}"),
        }
        let v = serde_json::json!({"type": "event", "time": crate::util::unix_time(), "level": level, "source": source, "message": message});
        self.broadcast(Message::Text(v.to_string().into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for s in [Stream::Status(1), Stream::Constellation(0), Stream::Video(0), Stream::Audio(1), Stream::Spectrum, Stream::NbSpectrum, Stream::NbZoom, Stream::Radio, Stream::Events, Stream::TxStatus(0), Stream::TxVideo(0), Stream::TxAudio(0), Stream::Ft8, Stream::Recorder] {
            assert_eq!(Stream::parse(&s.name()), Some(s));
        }
        assert_eq!(Stream::parse("rx2.video"), None);
        assert_eq!(Stream::parse("rx0.foo"), None);
        assert_eq!(Stream::parse("tx1.video"), None);
    }
}
