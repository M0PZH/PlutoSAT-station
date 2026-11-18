//! What decides when the recorder records: the per-mode detectors.
//!
//! A [`Detector`] sees the channel's audio at 8 kHz (and its level
//! readings) with stream positions (8 kHz samples since the stream
//! started) and reports where a signal starts and ends ([`Event`]); the
//! recorder ([`super::worker`]) adds the pre- and post-roll, writes the
//! audio and the detector's data records, and keeps the over if it had
//! enough signal. Modes:
//!
//! - "usb", "lsb", "cw": [`PowerGate`], the channel level (passband,
//!   before the AGC) over its noise floor;
//! - "rade": `super::rade::RadeDetector`, RADE V1 sync (feature `rade`).

use serde_json::{json, Value};
use std::collections::VecDeque;

/// What a detector reports.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A signal starts at this stream position (may lie in the past: the
    /// pre-roll is counted from here).
    Start(u64),
    /// The signal ended at this position (the post-roll follows).
    End(u64),
    /// A data record for the over's data file, at this position.
    Data { pos: u64, payload: Vec<u8> },
}

pub trait Detector: Send {
    /// Audio at 8 kHz; `pos`: the stream position of x[0].
    fn audio(&mut self, pos: u64, x: &[i16], ev: &mut Vec<Event>);
    /// A level reading of the channel (passband, before the AGC, dBFS) at
    /// stream position `pos` (10 per second).
    fn meter(&mut self, _pos: u64, _level_dbfs: f32, _ev: &mut Vec<Event>) {}
    /// The stream starts again (positions from 0).
    fn reset(&mut self);
    /// Live state for the status object.
    fn status(&self) -> Value;
    /// Signal time in the current over so far, s.
    fn signal_s(&self) -> f64;
    /// The over's summary (`info` of its meta), and start the next one.
    fn take_summary(&mut self) -> Value;
    /// The data file of the mode (name, header), if it has one.
    fn data_file(&self) -> Option<(&'static str, Vec<u8>)> {
        None
    }
    /// The decoder will cut overs at `at` (max_s): from there it is a new over.
    fn split(&mut self, _at: u64) {}
}

/// Level readings per second.
const METER_HZ: f64 = 10.0;

/// The power gate (SSB, CW): open when the level is `open_db` over the
/// noise floor for 300 ms, present while `close_db` over it, closed after
/// `hang_s` without. The floor is the 10th percentile of the last 5 min of
/// readings (updated every second; no gate in the first 5 s).
pub struct PowerGate {
    open_db: f32,
    close_db: f32,
    hang: u64,
    hist: VecDeque<f32>,
    floor: Option<f32>,
    since_floor: u32,
    above: u32,
    first_above: u64,
    open: bool,
    last_active: u64,
    // per over
    active_n: u64,
    sum_db: f64,
    max_db: f32,
    level: f32,
}

const HIST_N: usize = 3000;

impl PowerGate {
    pub fn new(open_db: f64, close_db: f64, hang_s: f64) -> PowerGate {
        PowerGate {
            open_db: open_db as f32,
            close_db: close_db as f32,
            hang: (hang_s * 8000.0) as u64,
            hist: VecDeque::with_capacity(HIST_N),
            floor: None,
            since_floor: 0,
            above: 0,
            first_above: 0,
            open: false,
            last_active: 0,
            active_n: 0,
            sum_db: 0.0,
            max_db: -200.0,
            level: -200.0,
        }
    }

    fn update_floor(&mut self) {
        let mut v: Vec<f32> = self.hist.iter().copied().collect();
        v.sort_by(f32::total_cmp);
        self.floor = Some(v[v.len() / 10]);
    }
}

impl Detector for PowerGate {
    fn audio(&mut self, _pos: u64, _x: &[i16], _ev: &mut Vec<Event>) {}

    fn meter(&mut self, pos: u64, l: f32, ev: &mut Vec<Event>) {
        self.level = l;
        if self.hist.len() == HIST_N {
            self.hist.pop_front();
        }
        self.hist.push_back(l);
        self.since_floor += 1;
        if self.hist.len() >= 50 && (self.floor.is_none() || self.since_floor >= 10) {
            self.since_floor = 0;
            self.update_floor();
        }
        let Some(floor) = self.floor else { return };
        let step = (8000.0 / METER_HZ) as u64;
        if !self.open {
            if l > floor + self.open_db {
                if self.above == 0 {
                    self.first_above = pos.saturating_sub(step);
                }
                self.above += 1;
                if self.above >= 3 {
                    self.open = true;
                    self.last_active = pos;
                    self.active_n += self.above as u64;
                    ev.push(Event::Start(self.first_above));
                }
            } else {
                self.above = 0;
            }
        } else {
            if l > floor + self.close_db {
                self.last_active = pos;
                self.active_n += 1;
                self.sum_db += l as f64;
                self.max_db = self.max_db.max(l);
            }
            if pos > self.last_active + self.hang {
                self.open = false;
                self.above = 0;
                ev.push(Event::End(self.last_active));
            }
        }
    }

    fn reset(&mut self) {
        let (o, c) = (self.open_db as f64, self.close_db as f64);
        let h = self.hang as f64 / 8000.0;
        let hist = std::mem::take(&mut self.hist);
        *self = PowerGate::new(o, c, h);
        // the floor stays valid across a restart of the stream
        self.hist = hist;
        if self.hist.len() >= 50 {
            self.update_floor();
        }
    }

    fn status(&self) -> Value {
        json!({"gate": if self.open { "open" } else { "closed" }, "level_dbfs": (self.level * 10.0).round() / 10.0,
               "floor_dbfs": self.floor.map(|f| (f * 10.0).round() / 10.0)})
    }

    fn signal_s(&self) -> f64 {
        self.active_n as f64 / METER_HZ
    }

    fn take_summary(&mut self) -> Value {
        let n = self.active_n.max(1);
        let v = json!({
            "level_dbfs": {"mean": ((self.sum_db / n as f64) * 10.0).round() / 10.0, "max": (self.max_db * 10.0).round() / 10.0},
            "floor_dbfs": self.floor.map(|f| (f * 10.0).round() / 10.0),
        });
        self.active_n = 0;
        self.sum_db = 0.0;
        self.max_db = -200.0;
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readings at 10 Hz: `f(t)` dBFS.
    fn run(g: &mut PowerGate, secs: f64, t0: f64, f: impl Fn(f64) -> f32) -> Vec<Event> {
        let mut ev = Vec::new();
        let n = (secs * 10.0) as u64;
        for k in 0..n {
            let t = t0 + k as f64 * 0.1;
            g.meter((t * 8000.0) as u64, f(t), &mut ev);
        }
        ev
    }

    #[test]
    fn opens_over_the_floor_and_hangs() {
        let mut g = PowerGate::new(8.0, 4.0, 3.0);
        // noise at -100 dBFS +-1 dB for 20 s: nothing
        let noise = |t: f64| -100.0 + ((t * 7.3).sin() as f32);
        assert!(run(&mut g, 20.0, 0.0, noise).is_empty());
        // a 5 s signal at -85 with a 1 s pause inside, then noise
        let sig = |t: f64| if (20.0..25.0).contains(&t) && !(22.0..23.0).contains(&t) { -85.0 } else { noise(t) };
        let ev = run(&mut g, 15.0, 20.0, sig);
        assert_eq!(ev.len(), 2, "{ev:?}");
        // opened at the first reading over the threshold, minus one reading
        assert!(matches!(ev[0], Event::Start(p) if (p as f64 / 8000.0 - 19.9).abs() < 0.15), "{ev:?}");
        // the pause is bridged; it ends at the last reading of the signal
        assert!(matches!(ev[1], Event::End(p) if (p as f64 / 8000.0 - 24.9).abs() < 0.15), "{ev:?}");
        assert!((g.signal_s() - 4.0).abs() < 0.3, "{}", g.signal_s());
        // a 0.2 s click does not open it
        let click = |t: f64| if (40.0..40.2).contains(&t) { -70.0 } else { noise(t) };
        assert!(run(&mut g, 10.0, 35.0, click).is_empty());
    }
}
