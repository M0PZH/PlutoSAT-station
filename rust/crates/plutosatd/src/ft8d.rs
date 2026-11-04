//! The background FT8 / FT4 decoder (api.md 6.5).
//!
//! The narrowband thread hands the decoder the 12 kHz audio of one source
//! (a channel of its own, or a user's session tuned to the dial; see
//! [`Want`]) as [`Block`]s through a bounded queue, stamped with the
//! system clock when the ring data was read; it never waits for the
//! decoder. The decoder thread ("ft8d", nice 10 by default, so the receive
//! threads come first) places the samples by their UTC into slot buffers
//! ([`AudioClock`], [`Slotter`]: integer sample arithmetic), decodes each
//! slot when it is complete (plutosat-ft8), keeps the decodes in a
//! bounded history and sends them to the WebSocket clients that subscribed
//! to `ft8` (`ft8.decodes`).
//!
//! Slots are aligned to UTC by the board's system clock: it must be NTP
//! synchronised (FT8 tolerates about +-1 s; the decoder searches -2.0 ..
//! +2.5 s). [`clock_status`] reports what the kernel knows (adjtimex).

use crate::config::Ft8Cfg;
use crate::hub::{Hub, Stream};
use crate::nb::session::SessionCfg;
use crate::nb::NbShared;
use crate::util::{round, unix_us};
use axum::extract::ws::Message;
use plutosat_ft8::{Decoder, DecoderConfig};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Audio sample rate.
pub const RATE: i64 = 12_000;
/// Blocks queued for the decoder thread (30 ms each: about a minute).
const QUEUE_BLOCKS: usize = 2048;
/// Slots with less audio than this fraction are not decoded.
const MIN_COVERAGE: f64 = 0.4;
/// Slots the CPU statistics are taken over.
const CPU_WINDOW: usize = 20;

// ------------------------------------------------------------------ timing

/// The UTC of the audio sample counter, from the read time stamps of the
/// blocks. A block's last sample left the demodulator when the ring data
/// that completed it was read (`read_us`, system clock) minus the
/// demodulator's delay; stamps can only be late (scheduling), never early,
/// so the estimate of counter 0's UTC is the minimum over the last 10 s
/// of blocks. A jump of more than 1 s against it is a step of the system
/// clock (NTP setting it): the estimate starts over there.
#[derive(Debug, Clone, Default)]
pub struct AudioClock {
    /// Monotonic deque of (read_us, origin_us).
    q: VecDeque<(i64, i64)>,
}

impl AudioClock {
    pub fn reset(&mut self) {
        self.q.clear();
    }

    /// One block: the counter of its first sample, its length, the Unix µs
    /// when its last sample was read, the delay (µs). Returns the Unix µs
    /// of counter 0.
    pub fn add(&mut self, counter: u64, n: usize, read_us: i64, delay_us: i64) -> i64 {
        let v = read_us - ((counter + n as u64) as i128 * 1_000_000 / RATE as i128) as i64 - delay_us;
        if self.q.front().is_some_and(|f| (v - f.1).abs() > 1_000_000) {
            self.q.clear();
        }
        while self.q.back().is_some_and(|b| b.1 >= v) {
            self.q.pop_back();
        }
        self.q.push_back((read_us, v));
        while self.q.len() > 1 && self.q[0].0 < read_us - 10_000_000 {
            self.q.pop_front();
        }
        self.q[0].1
    }

    /// Unix µs of sample `counter`.
    pub fn utc_us(&self, counter: u64) -> Option<i64> {
        self.q.front().map(|f| f.1 + (counter as i128 * 1_000_000 / RATE as i128) as i64)
    }
}

/// One slot of audio, its first sample at the slot boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotAudio {
    /// UTC of the boundary, ms.
    pub slot_ms: i64,
    pub samples: Vec<f32>,
    /// Samples written (silence filled in for gaps not counted).
    pub written: usize,
}

impl SlotAudio {
    pub fn coverage(&self) -> f64 {
        self.written as f64 / self.samples.len().max(1) as f64
    }
}

struct Cur {
    k: i64,
    buf: Vec<f32>,
    w: usize,
    written: usize,
}

/// Cuts a stream of time-stamped 12 kHz blocks into slots, in integer
/// sample numbers since the epoch (n = round(t x 12000), slot k = n div
/// L): the same rules as plutosat-ft8's `js/ft8-slots.js`. A block stamped
/// within 10 ms of the stream position counts as contiguous (stamp jitter
/// does not move the stream); later is a gap (silence); earlier by up to
/// 2 s overwrites the current slot from there (samples of a slot already
/// handed over are dropped); earlier by more starts over (the clock was set
/// back).
pub struct Slotter {
    period_ms: i64,
    len: i64,
    cur: Option<Cur>,
    next: Option<i64>,
    last_done: Option<i64>,
}

impl Slotter {
    pub fn new(period_ms: i64) -> Slotter {
        Slotter { period_ms, len: period_ms * RATE / 1000, cur: None, next: None, last_done: None }
    }

    pub fn period_ms(&self) -> i64 {
        self.period_ms
    }

    /// `x` with its first sample at Unix µs `t_us`; finished slots go to `out`.
    pub fn push(&mut self, t_us: i64, x: &[i16], out: &mut Vec<SlotAudio>) {
        let mut n = (3 * t_us + 125).div_euclid(250); // round(t_us * 12000 / 1e6)
        if let Some(e) = self.next {
            let d = n - e;
            if d.abs() <= RATE / 100 {
                n = e;
            } else if d < -2 * RATE {
                self.finish(out);
                self.last_done = None;
            }
        }
        let mut off = 0usize;
        while off < x.len() {
            let a = n + off as i64;
            let k = a.div_euclid(self.len);
            let floor_k = self.cur.as_ref().map(|c| c.k).or(self.last_done.map(|d| d + 1));
            if let Some(f) = floor_k.filter(|f| k < *f) {
                off += ((f * self.len - a) as usize).min(x.len() - off);
                continue;
            }
            if self.cur.as_ref().is_none_or(|c| c.k != k) {
                self.finish(out);
                self.cur = Some(Cur { k, buf: vec![0.0; self.len as usize], w: 0, written: 0 });
            }
            let len = self.len as usize;
            let c = self.cur.as_mut().unwrap();
            let pos = (a - k * self.len) as usize;
            if pos > c.w {
                c.buf[c.w..pos].fill(0.0);
            }
            let m = (x.len() - off).min(len - pos);
            for (o, v) in c.buf[pos..pos + m].iter_mut().zip(&x[off..off + m]) {
                *o = *v as f32;
            }
            c.w = pos + m;
            c.written += m;
            off += m;
            if c.w >= len {
                self.finish(out);
            }
        }
        self.next = Some(n + x.len() as i64);
    }

    /// Hand over the current slot now and forget the position.
    pub fn flush(&mut self, out: &mut Vec<SlotAudio>) {
        self.finish(out);
        self.next = None;
        self.last_done = None;
    }

    fn finish(&mut self, out: &mut Vec<SlotAudio>) {
        let Some(mut c) = self.cur.take() else { return };
        if c.written == 0 {
            return;
        }
        let w = c.w;
        c.buf[w..].fill(0.0);
        self.last_done = Some(c.k);
        out.push(SlotAudio { slot_ms: c.k * self.period_ms, samples: c.buf, written: c.written.min(self.len as usize) });
    }
}

/// What the kernel knows about the system clock (adjtimex): whether it is
/// synchronised (NTP), its estimated and maximum error.
pub fn clock_status() -> Value {
    // SAFETY: adjtimex with modes = 0 only reads; the struct is plain data
    let mut t: libc::timex = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::adjtimex(&mut t) };
    if r < 0 {
        return json!({"source": "system", "synchronized": null, "error": std::io::Error::last_os_error().to_string()});
    }
    let sync = r != libc::TIME_ERROR && t.status & libc::STA_UNSYNC == 0;
    json!({
        "source": "system",
        "synchronized": sync,
        "maxerror_ms": round(t.maxerror as f64 / 1000.0, 1),
        "esterror_ms": round(t.esterror as f64 / 1000.0, 1),
        "warning": (!sync).then_some("the system clock is not synchronised (NTP): the slots may be misaligned"),
    })
}

// ------------------------------------------------------------------ link to the narrowband thread

/// The audio the decoder wants from the narrowband thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    /// A channel of its own with these settings.
    Channel(SessionCfg),
    /// The audio of a user's USB session tuned to this dial (IF Hz, +-1 Hz).
    Session { freq_hz: f64 },
}

/// A block of audio for the decoder.
#[derive(Debug, Clone)]
pub struct Block {
    /// The session (channel source: the decoder's own) the audio comes from.
    pub src: u32,
    /// Audio sample counter of samples[0] (12 kHz, since the session started).
    pub counter: u64,
    pub samples: Vec<i16>,
    /// Unix µs when the ring data that completed the block was read.
    pub read_us: i64,
    /// Demodulator delay, µs.
    pub delay_us: i64,
}

/// What the narrowband thread reports back.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LinkState {
    pub channel: Option<usize>,
    pub session: Option<u32>,
    pub error: Option<String>,
}

/// Shared by the decoder and the narrowband thread.
pub struct Link {
    pub want: Mutex<Option<Want>>,
    pub state: Mutex<LinkState>,
    tx: SyncSender<Block>,
    pub dropped: AtomicU64,
}

impl Link {
    /// Queue a block (dropped, and counted, if the decoder is behind).
    pub fn push(&self, b: Block) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(b) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// ------------------------------------------------------------------ manager

#[derive(Debug, Clone, Default)]
struct Stats {
    slots: u64,
    skipped: u64,
    decodes: u64,
    last_slot: Option<f64>,
    last: Value,
    cpu_ms: VecDeque<f64>,
    wall_ms: VecDeque<f64>,
}

pub struct Ft8Shared {
    pub cfg: Mutex<Ft8Cfg>,
    pub link: Arc<Link>,
    nb: Arc<NbShared>,
    stats: Mutex<Stats>,
    history: Mutex<VecDeque<Value>>,
    /// Unix µs of the last block received (0: none).
    last_block_us: AtomicI64,
    gen: AtomicU64,
}

/// The decoder (API side).
pub struct Ft8d {
    pub shared: Arc<Ft8Shared>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn want_of(c: &Ft8Cfg) -> Option<Want> {
    if !c.enabled {
        return None;
    }
    Some(match c.source.as_str() {
        "session" => Want::Session { freq_hz: c.freq_hz },
        _ => Want::Channel(SessionCfg {
            freq_hz: c.freq_hz,
            mode: "usb".into(),
            filter_hz: c.filter_hz,
            agc: c.agc.clone(),
            name: c.mode.clone(),
            ..Default::default()
        }),
    })
}

fn decoder_of(c: &Ft8Cfg) -> Decoder {
    let mut d = DecoderConfig::new(c.ft8_mode());
    d.passes = c.passes;
    if c.max_candidates > 0 {
        d.max_candidates = c.max_candidates;
    }
    d.freq_min = c.freq_min_hz as f32;
    d.freq_max = c.freq_max_hz as f32;
    Decoder::new(d)
}

impl Ft8d {
    /// The decoder; it takes its audio from `nb`'s thread (registers its link there).
    pub fn new(cfg: Ft8Cfg, hub: Arc<Hub>, nb: Arc<NbShared>) -> Ft8d {
        let (tx, rx) = sync_channel(QUEUE_BLOCKS);
        let link = Arc::new(Link { want: Mutex::new(want_of(&cfg)), state: Mutex::new(LinkState::default()), tx, dropped: AtomicU64::new(0) });
        *nb.ft8.lock().unwrap() = Some(link.clone());
        let shared = Arc::new(Ft8Shared {
            cfg: Mutex::new(cfg),
            link,
            nb,
            stats: Mutex::new(Stats::default()),
            history: Mutex::new(VecDeque::new()),
            last_block_us: AtomicI64::new(0),
            gen: AtomicU64::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, st) = (shared.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("ft8d".into()).spawn(move || Worker::new(sh, hub, rx, st).run()).expect("spawn ft8d thread");
        Ft8d { shared, stop, thread: Mutex::new(Some(thread)) }
    }

    /// A new configuration (validated): applied at once (a running slot is
    /// dropped when the mode changes).
    pub fn set_config(&self, cfg: Ft8Cfg) {
        *self.shared.link.want.lock().unwrap() = want_of(&cfg);
        *self.shared.cfg.lock().unwrap() = cfg;
        self.shared.gen.fetch_add(1, Ordering::SeqCst);
    }

    /// `GET /api/ft8`, `ft8.status`.
    pub fn status_json(&self) -> Value {
        self.shared.status_json()
    }

    /// Decodes of the history (oldest first): slots after `since` (UTC s), the last `limit`.
    pub fn decodes_json(&self, since: Option<f64>, limit: usize) -> Value {
        let h = self.shared.history.lock().unwrap();
        let v: Vec<&Value> = h.iter().filter(|d| since.is_none_or(|s| d["slot"].as_f64().unwrap_or(0.0) > s)).collect();
        let skip = v.len().saturating_sub(limit);
        json!({"decodes": v[skip..], "total": h.len()})
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        *self.shared.link.want.lock().unwrap() = None;
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for Ft8d {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Ft8Shared {
    fn status_json(&self) -> Value {
        let c = self.cfg.lock().unwrap().clone();
        let link = self.link.state.lock().unwrap().clone();
        let st = self.stats.lock().unwrap().clone();
        let lnb = self.nb.radio.lock().unwrap().lnb_lo_hz;
        let period = c.ft8_mode().slot_time() as f64;
        let last = self.last_block_us.load(Ordering::Relaxed);
        let fresh = last > 0 && unix_us() - last < 2_000_000;
        let state = if !c.enabled {
            "off"
        } else if link.error.is_some() {
            "error"
        } else if fresh {
            "running"
        } else {
            "waiting"
        };
        let mean = |v: &VecDeque<f64>| (!v.is_empty()).then(|| round(v.iter().sum::<f64>() / v.len() as f64, 1));
        let max = |v: &VecDeque<f64>| v.iter().cloned().reduce(f64::max).map(|x| round(x, 1));
        json!({
            "enabled": c.enabled,
            "state": state,
            "error": link.error,
            "mode": c.mode,
            "slot_seconds": period,
            "freq_hz": c.freq_hz,
            "downlink_hz": c.freq_hz + lnb,
            "source": {"kind": c.source, "channel": link.channel, "session": link.session},
            "clock": clock_status(),
            "slots": st.slots,
            "slots_skipped": st.skipped,
            "decodes": st.decodes,
            "last_slot": st.last_slot,
            "last": st.last,
            "cpu_ms": {"mean": mean(&st.cpu_ms), "max": max(&st.cpu_ms), "slots": st.cpu_ms.len()},
            "wall_ms": {"mean": mean(&st.wall_ms), "max": max(&st.wall_ms)},
            "cpu_pct": mean(&st.cpu_ms).map(|m| round(m / (period * 10.0), 2)),
            "blocks_dropped": self.link.dropped.load(Ordering::Relaxed),
            "history": self.history.lock().unwrap().len(),
            "config": c,
        })
    }
}

// ------------------------------------------------------------------ decoder thread

fn thread_cpu_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn set_nice(nice: i32) {
    // SAFETY: plain syscalls on the calling thread
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        if libc::setpriority(libc::PRIO_PROCESS as _, tid, nice) != 0 {
            tracing::warn!("ft8d: nice {nice}: {}", std::io::Error::last_os_error());
        }
    }
}

struct Worker {
    sh: Arc<Ft8Shared>,
    hub: Arc<Hub>,
    rx: Receiver<Block>,
    stop: Arc<AtomicBool>,
    gen: u64,
    cfg: Ft8Cfg,
    dec: Decoder,
    slotter: Slotter,
    clock: AudioClock,
    src: Option<u32>,
    out: Vec<SlotAudio>,
}

impl Worker {
    fn new(sh: Arc<Ft8Shared>, hub: Arc<Hub>, rx: Receiver<Block>, stop: Arc<AtomicBool>) -> Worker {
        let cfg = sh.cfg.lock().unwrap().clone();
        let gen = sh.gen.load(Ordering::SeqCst);
        Worker {
            dec: decoder_of(&cfg),
            slotter: Slotter::new((cfg.ft8_mode().slot_time() * 1000.0) as i64),
            cfg,
            gen,
            sh,
            hub,
            rx,
            stop,
            clock: AudioClock::default(),
            src: None,
            out: Vec::new(),
        }
    }

    fn reconfigure(&mut self) {
        let cfg = self.sh.cfg.lock().unwrap().clone();
        if cfg.nice != self.cfg.nice {
            set_nice(cfg.nice);
        }
        let period = (cfg.ft8_mode().slot_time() * 1000.0) as i64;
        if period != self.slotter.period_ms() || !cfg.enabled || cfg.freq_hz != self.cfg.freq_hz || cfg.source != self.cfg.source {
            // another mode, dial or source: what was collected does not belong to it
            self.slotter = Slotter::new(period);
            self.clock.reset();
            self.src = None;
        }
        if cfg.mode != self.cfg.mode || cfg.passes != self.cfg.passes || cfg.max_candidates != self.cfg.max_candidates {
            // the CPU figures are those of one setting
            let mut st = self.sh.stats.lock().unwrap();
            st.cpu_ms.clear();
            st.wall_ms.clear();
        }
        self.dec = decoder_of(&cfg);
        self.cfg = cfg;
    }

    fn run(mut self) {
        set_nice(self.cfg.nice);
        while !self.stop.load(Ordering::SeqCst) {
            let g = self.sh.gen.load(Ordering::SeqCst);
            if g != self.gen {
                self.gen = g;
                self.reconfigure();
            }
            match self.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(b) => self.block(b),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let slots = std::mem::take(&mut self.out);
            for s in slots {
                self.decode(s);
            }
        }
    }

    fn block(&mut self, b: Block) {
        if !self.cfg.enabled {
            return;
        }
        self.sh.last_block_us.store(b.read_us, Ordering::Relaxed);
        if self.src != Some(b.src) {
            // another session: another sample counter
            self.src = Some(b.src);
            self.clock.reset();
        }
        self.clock.add(b.counter, b.samples.len(), b.read_us, b.delay_us);
        let t = self.clock.utc_us(b.counter).unwrap_or(b.read_us);
        self.slotter.push(t, &b.samples, &mut self.out);
    }

    fn decode(&mut self, a: SlotAudio) {
        let slot = a.slot_ms as f64 / 1000.0;
        if a.coverage() < MIN_COVERAGE {
            self.sh.stats.lock().unwrap().skipped += 1;
            tracing::debug!("ft8d: slot {slot}: {:.0} % of the audio, not decoded", a.coverage() * 100.0);
            return;
        }
        let (c0, t0) = (thread_cpu_ns(), Instant::now());
        let ds = self.dec.decode(&a.samples, a.slot_ms.div_euclid(1000));
        let cpu_ms = (thread_cpu_ns() - c0) as f64 / 1e6;
        let wall_ms = t0.elapsed().as_secs_f64() * 1e3;
        let dial = self.cfg.freq_hz;
        let lnb = self.sh.nb.radio.lock().unwrap().lnb_lo_hz;
        let rows: Vec<Value> = ds
            .iter()
            .map(|d| {
                let mut s = String::new();
                plutosat_ft8::ffi::decode_to_json(d, &mut s);
                let mut v: Value = serde_json::from_str(&s).unwrap_or_else(|_| json!({"text": d.message.text}));
                v["slot"] = json!(slot);
                v["rf_hz"] = json!(round(dial + d.freq_hz as f64, 1));
                v["downlink_hz"] = json!(round(dial + lnb + d.freq_hz as f64, 1));
                v
            })
            .collect();
        {
            let mut h = self.sh.history.lock().unwrap();
            h.extend(rows.iter().cloned());
            let keep = self.cfg.history;
            while h.len() > keep {
                h.pop_front();
            }
        }
        let last = json!({"slot": slot, "decodes": rows.len(), "cpu_ms": round(cpu_ms, 1), "wall_ms": round(wall_ms, 1),
                          "coverage": round(a.coverage(), 3)});
        {
            let mut st = self.sh.stats.lock().unwrap();
            st.slots += 1;
            st.decodes += rows.len() as u64;
            st.last_slot = Some(slot);
            st.last = last;
            st.cpu_ms.push_back(cpu_ms);
            st.wall_ms.push_back(wall_ms);
            while st.cpu_ms.len() > CPU_WINDOW {
                st.cpu_ms.pop_front();
                st.wall_ms.pop_front();
            }
        }
        tracing::debug!("ft8d: slot {slot}: {} decodes, {cpu_ms:.0} ms CPU", rows.len());
        let m = json!({
            "type": "ft8.decodes", "slot": slot, "mode": self.cfg.mode, "freq_hz": dial, "downlink_hz": dial + lnb,
            "decodes": rows, "cpu_ms": round(cpu_ms, 1), "wall_ms": round(wall_ms, 1), "coverage": round(a.coverage(), 3),
        });
        self.hub.publish_control(&[Stream::Ft8], Message::Text(m.to_string().into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0_US: i64 = 1_762_250_400_000_000; // a slot boundary (FT8 and FT4)

    fn blocks(sl: &mut Slotter, t_us: i64, secs: f64, first: i16, out: &mut Vec<SlotAudio>) {
        let n = (secs * RATE as f64) as usize;
        let mut k = 0;
        while k < n {
            let m = 360.min(n - k);
            let x: Vec<i16> = (0..m).map(|i| first.wrapping_add(((k + i) % 30000) as i16)).collect();
            sl.push(t_us + (k as i64 * 1_000_000) / RATE, &x, out);
            k += m;
        }
    }

    #[test]
    fn slots_cut_at_the_boundary() {
        let mut s = Slotter::new(15_000);
        let mut out = Vec::new();
        blocks(&mut s, T0_US - 3_200_000, 3.2 + 30.0, 0, &mut out);
        assert_eq!(out.iter().map(|a| a.slot_ms).collect::<Vec<_>>(), [T0_US / 1000 - 15_000, T0_US / 1000, T0_US / 1000 + 15_000]);
        assert_eq!(out[1].samples[0], (38_400 % 30_000) as f32); // the stream sample 3.2 s in
        assert_eq!(out[1].written, 180_000);
        assert!((out[0].coverage() - 3.2 / 15.0).abs() < 1e-3);
        // a stamp a microsecond before the boundary is the boundary
        let mut s = Slotter::new(7_500);
        let mut out = Vec::new();
        s.push(T0_US - 1, &[1; 90_000], &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].slot_ms, T0_US / 1000);
    }

    #[test]
    fn jitter_gaps_and_steps() {
        let mut s = Slotter::new(15_000);
        let mut out = Vec::new();
        s.push(T0_US, &[1; 12_000], &mut out);
        s.push(T0_US + 1_004_000, &[2; 12_000], &mut out); // 4 ms late: contiguous
        s.push(T0_US + 2_100_000, &[3; 12_000], &mut out); // 100 ms gap
        s.push(T0_US + 2_600_000, &[4; 1_200], &mut out); // 0.5 s back
        s.flush(&mut out);
        let a = &out[0].samples;
        assert_eq!((a[11_999], a[12_000], a[23_999], a[24_000], a[25_199], a[25_200]), (1.0, 2.0, 2.0, 0.0, 0.0, 3.0));
        assert_eq!((a[31_199], a[31_200], a[32_399], a[32_400]), (3.0, 4.0, 4.0, 0.0));
        // the clock set back an hour: starts over
        let mut s = Slotter::new(15_000);
        let mut out = Vec::new();
        blocks(&mut s, T0_US + 3_600_000_000, 20.0, 0, &mut out);
        blocks(&mut s, T0_US, 15.0, 7, &mut out);
        assert_eq!(out.last().unwrap().slot_ms, T0_US / 1000);
        assert_eq!(out.last().unwrap().samples[0], 7.0);
    }

    #[test]
    fn clock_takes_the_earliest_stamp_and_follows_steps() {
        let mut c = AudioClock::default();
        let s0 = T0_US - 3_200_000; // UTC of counter 0
        for k in 0..400u64 {
            let late = ((k * 7919) % 21) as i64 * 1000;
            c.add(k * 360, 360, s0 + ((k + 1) * 360 * 1_000_000 / 12_000) as i64 + 12_800 + late, 12_800);
        }
        assert_eq!(c.utc_us(0), Some(s0));
        assert_eq!(c.utc_us(38_400), Some(T0_US));
        // NTP stepped the clock 5 s forward
        let k = 400u64;
        c.add(k * 360, 360, s0 + 5_000_000 + ((k + 1) * 360 * 1_000_000 / 12_000) as i64 + 12_800, 12_800);
        assert_eq!(c.utc_us(0), Some(s0 + 5_000_000));
    }
}
