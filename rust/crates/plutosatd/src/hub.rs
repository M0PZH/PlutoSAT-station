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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Status(u8),
    Constellation(u8),
    Video(u8),
    Audio(u8),
    Spectrum,
    Radio,
    Events,
}

impl Stream {
    pub fn name(&self) -> String {
        match self {
            Stream::Status(n) => format!("rx{n}.status"),
            Stream::Constellation(n) => format!("rx{n}.constellation"),
            Stream::Video(n) => format!("rx{n}.video"),
            Stream::Audio(n) => format!("rx{n}.audio"),
            Stream::Spectrum => "spectrum".into(),
            Stream::Radio => "radio".into(),
            Stream::Events => "events".into(),
        }
    }

    pub fn parse(s: &str) -> Option<Stream> {
        match s {
            "spectrum" => return Some(Stream::Spectrum),
            "radio" => return Some(Stream::Radio),
            "events" => return Some(Stream::Events),
            _ => {}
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
    fn latest_key(&self) -> u32 {
        match self {
            Stream::Status(n) => 0x100 | *n as u32,
            Stream::Constellation(n) => 0x200 | *n as u32,
            Stream::Spectrum => 0x300,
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
    subs: Mutex<Vec<Stream>>,
    spec: Mutex<SpecOpts>,
    queue: Mutex<ClientQueue>,
    notify: Notify,
    pub closed: AtomicBool,
}

impl Client {
    pub fn subscribe(&self, s: Stream) {
        let mut v = self.subs.lock().unwrap();
        if !v.contains(&s) {
            v.push(s);
            match s {
                // start at the next key frame, flagged as a new timeline
                Stream::Video(n) => self.queue.lock().unwrap().reset_video(n as u32),
                Stream::Audio(n) => self.queue.lock().unwrap().reset_audio(n as u32),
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

    pub fn set_spec_opts(&self, o: SpecOpts) {
        *self.spec.lock().unwrap() = o;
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

    pub fn add(&self, role: Role) -> Arc<Client> {
        let c = Arc::new(Client {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            role,
            subs: Mutex::new(Vec::new()),
            spec: Mutex::new(SpecOpts::default()),
            queue: Mutex::new(ClientQueue::new(self.limits)),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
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

    /// A control message to every client.
    pub fn broadcast(&self, msg: Message) {
        for c in self.clients.read().unwrap().iter() {
            c.send_control(msg.clone());
        }
    }

    pub fn publish_video(&self, slot: u8, m: Media) {
        self.each(Stream::Video(slot), |c| c.with_queue(|q| q.push_video(m.clone())));
    }

    pub fn publish_audio(&self, slot: u8, m: Media) {
        self.each(Stream::Audio(slot), |c| c.with_queue(|q| q.push_audio(m.clone())));
    }

    /// A spectrum frame, encoded once per distinct client option set.
    pub fn publish_spectrum(&self, encode: impl Fn(SpecOpts) -> Vec<u8>) {
        let mut cache: HashMap<SpecOpts, Bytes> = HashMap::new();
        self.each(Stream::Spectrum, |c| {
            let o = *c.spec.lock().unwrap();
            let b = cache.entry(o).or_insert_with(|| Bytes::from(encode(o))).clone();
            c.send_latest(Stream::Spectrum, Message::Binary(b));
        });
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
        for s in [Stream::Status(1), Stream::Constellation(0), Stream::Video(0), Stream::Audio(1), Stream::Spectrum, Stream::Radio, Stream::Events] {
            assert_eq!(Stream::parse(&s.name()), Some(s));
        }
        assert_eq!(Stream::parse("rx2.video"), None);
        assert_eq!(Stream::parse("rx0.foo"), None);
    }
}
