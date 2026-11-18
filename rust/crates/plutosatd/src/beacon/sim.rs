//! The simulated LNB of `plutosatd --sim`: its free-running crystal moves
//! every downlink signal by the same, slowly changing amount.
//!
//! `shift_at(t)` is the IF shift (Hz) of every received signal at time t
//! (seconds since [`SimLnb::epoch`]): an initial offset, a linear drift and
//! a random walk (Gaussian steps once per second, linearly interpolated,
//! RMS `walk_hz` per square root of a second), deterministic for a seed.
//! The simulated narrowband core ([`crate::nb::fake`]), the simulated DATV
//! receiver ([`crate::rx::fake`]) and the simulated wideband spectrum apply
//! it; what the station transmits is not shifted on its way up, only on
//! its way down, like everything else on the downlink.

use std::sync::Mutex;
use std::time::Instant;

pub struct SimLnb {
    pub epoch: Instant,
    pub offset_hz: f64,
    pub drift_hz_s: f64,
    pub walk_hz: f64,
    seed: u64,
    /// The random walk at whole seconds.
    walk: Mutex<Vec<f64>>,
}

fn gauss(seed: u64, i: u64) -> f64 {
    let h = |k: u64| {
        let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ k.wrapping_add(0x632B_E59B_D9B4_E019);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    };
    let (u, v) = (h(2 * i).max(1e-12), h(2 * i + 1));
    (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
}

impl SimLnb {
    pub fn new(offset_hz: f64, drift_hz_s: f64, walk_hz: f64, seed: u64) -> SimLnb {
        SimLnb { epoch: Instant::now(), offset_hz, drift_hz_s, walk_hz, seed, walk: Mutex::new(vec![0.0]) }
    }

    /// No shift at all.
    pub fn is_zero(&self) -> bool {
        self.offset_hz == 0.0 && self.drift_hz_s == 0.0 && self.walk_hz == 0.0
    }

    /// The IF shift at `t` seconds since the epoch, Hz.
    pub fn shift_at(&self, t: f64) -> f64 {
        let t = t.max(0.0);
        let mut w = 0.0;
        if self.walk_hz != 0.0 {
            let k = t.floor() as usize;
            let mut v = self.walk.lock().unwrap();
            while v.len() < k + 2 {
                let i = v.len() as u64;
                let last = *v.last().unwrap();
                v.push(last + self.walk_hz * gauss(self.seed, i));
            }
            let f = t - k as f64;
            w = v[k] + (v[k + 1] - v[k]) * f;
        }
        self.offset_hz + self.drift_hz_s * t + w
    }

    /// The shift now.
    pub fn shift_now(&self) -> f64 {
        self.shift_at(self.epoch.elapsed().as_secs_f64())
    }

    /// Seconds since the epoch of an instant.
    pub fn t_of(&self, i: Instant) -> f64 {
        i.saturating_duration_since(self.epoch).as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_and_walk() {
        let l = SimLnb::new(100.0, 2.0, 0.0, 1);
        assert_eq!(l.shift_at(10.0), 120.0);
        let w = SimLnb::new(0.0, 0.0, 1.0, 5);
        let a = w.shift_at(100.0);
        assert_eq!(a, SimLnb::new(0.0, 0.0, 1.0, 5).shift_at(100.0), "deterministic");
        // continuous between the seconds
        assert!((w.shift_at(3.5) - 0.5 * (w.shift_at(3.0) + w.shift_at(4.0))).abs() < 1e-9);
        // RMS about 1 Hz per sqrt(s): over 10000 s about 100 Hz
        let d: f64 = (0..10000).map(|k| (w.shift_at(k as f64 + 1.0) - w.shift_at(k as f64)).powi(2)).sum::<f64>() / 10000.0;
        assert!((d.sqrt() - 1.0).abs() < 0.05, "{}", d.sqrt());
    }
}
