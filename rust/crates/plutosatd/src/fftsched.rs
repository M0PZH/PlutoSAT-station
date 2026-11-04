//! Time-sharing of the one PL FFT core between its spectrum sources (the
//! DATV wideband view of rx0, the narrowband overview on nbiq channel 4, a
//! zoom on a user's 48 kS/s channel): pure scheduling logic on a clock in
//! seconds that the caller supplies (the spectrum thread passes the
//! monotonic clock, the tests a simulated one).
//!
//! * Shares of the FFT time ([`BUDGET`] in all): every active source first
//!   gets an equal share. Its NAVG is the most that fits one average plus
//!   the per-frame overhead (register writes, reading the 4096 result
//!   words: measured, [`Scheduler::overhead_s`]) into its share at its
//!   target rate: `navg = floor((share / fps - overhead) / T)`, `T` = one
//!   FFT frame of the source's length N at its sample rate (`N / fs` + the
//!   transform, 533 us at N = 4096, fft/README). What a source cannot use (the 600 kS/s overview needs
//!   7.4 ms per frame: at 30 fps NAVG 1 or 2 leaves time over) goes to the
//!   others. A source whose single frame at its target rate needs more
//!   than its share (a 48 kS/s channel: 86 ms per frame) runs with NAVG 1
//!   at the rate its share allows.
//! * Deadlines: each source is due every `1 / fps`. The scheduler runs the
//!   due source with the earliest deadline (ties: the one served longest
//!   ago), so the sources take turns (round robin); a source that is
//!   behind catches up (up to [`CATCH_UP_S`]), further behind it is
//!   rescheduled from now (no long bursts).
//! * Achieved frame rates are measured over the last [`RATE_WINDOW_S`].

use std::collections::VecDeque;

/// Fraction of the FFT time the averages and their per-frame overhead
/// may use.
pub const BUDGET: f64 = 0.95;
/// Per-frame overhead assumed before it is measured, s.
pub const OVERHEAD_S: f64 = 2e-3;
/// How far behind a source may fall and still catch up, s.
pub const CATCH_UP_S: f64 = 0.15;
/// NAVG range of the core.
pub const NAVG_MAX: u32 = 256;
/// Window of the achieved-rate measurement.
pub const RATE_WINDOW_S: f64 = 3.0;

/// Which spectrum a source produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SrcKey {
    /// The wideband view (`spectrum` stream): an AD9363 channel at the ADC rate.
    Wide,
    /// The narrowband overview (`nb.spectrum`): nbiq channel 4.
    Overview,
    /// A zoom on user channel c (`nb.zoom`, to the session's client).
    Zoom(u8),
}

impl SrcKey {
    pub fn name(&self) -> String {
        match self {
            SrcKey::Wide => "wide".into(),
            SrcKey::Overview => "nb".into(),
            SrcKey::Zoom(c) => format!("nb{c}"),
        }
    }
}

/// One FFT frame of `n` points at `fs`: the samples + processing and
/// unloading, `n log2 n + n` clocks at 100 MHz + a little (fft/README: 535
/// / 248 / 114 / 53 us for 4096 / 2048 / 1024 / 512; 533 us at 4096 as
/// before the run-time length).
pub fn fft_frame_s(fs: f64, n: u32) -> f64 {
    let n = n.clamp(512, 4096) as f64;
    n / fs + (n * n.log2() + n + 52.0) * 1e-8
}

/// What a source asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Demand {
    pub key: SrcKey,
    /// Target frames per second.
    pub fps: f64,
    /// Input sample rate.
    pub fs: f64,
    /// Transform length.
    pub n: u32,
}

#[derive(Debug, Clone)]
struct Entry {
    d: Demand,
    navg: u32,
    /// Frame rate it is scheduled at: the target, or less when one frame
    /// alone is longer than its share.
    fps: f64,
    due: f64,
    last_run: f64,
    done: VecDeque<f64>,
    since: f64,
    busy_s: VecDeque<(f64, f64)>,
}

/// The next thing to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    /// Run one average of `navg` frames of this source.
    Run { key: SrcKey, navg: u32 },
    /// Nothing due before this time (or nothing active: `f64::INFINITY`).
    Wait(f64),
}

/// Achieved figures of a source.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct SrcStats {
    pub fps_target: f64,
    /// The rate it is scheduled at (below the target when its share is short).
    pub fps_sched: f64,
    pub fps: f64,
    pub navg: u32,
    /// Fraction of the FFT time it used over the window.
    pub load: f64,
}

#[derive(Debug)]
pub struct Scheduler {
    entries: Vec<Entry>,
    /// Measured per-frame overhead (EWMA), s.
    pub overhead_s: f64,
    planned_ovh: f64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Scheduler { entries: Vec::new(), overhead_s: OVERHEAD_S, planned_ovh: OVERHEAD_S }
    }
}

/// NAVG and cost (fraction of the FFT time) of a demand in a share.
fn fit(d: &Demand, share: f64, ovh: f64) -> Option<(u32, f64)> {
    let t = fft_frame_s(d.fs, d.n);
    let n = ((share / d.fps - ovh) / t).floor();
    (n >= 1.0).then(|| {
        let n = (n as u32).min(NAVG_MAX);
        (n, d.fps * (n as f64 * t + ovh))
    })
}

impl Scheduler {
    pub fn new() -> Scheduler {
        Scheduler::default()
    }

    /// NAVG for a demand when `n` equal sources share the FFT (assumed
    /// overhead).
    pub fn navg_for(d: &Demand, n: usize) -> u32 {
        fit(d, BUDGET / n.max(1) as f64, OVERHEAD_S).map(|x| x.0).unwrap_or(1)
    }

    /// Shares: (navg, scheduled fps) per demand.
    pub fn allocate(demands: &[Demand], ovh: f64) -> Vec<(u32, f64)> {
        let n = demands.len();
        let mut out: Vec<Option<(u32, f64)>> = vec![None; n];
        let mut budget = BUDGET;
        loop {
            let free: Vec<usize> = (0..n).filter(|&i| out[i].is_none()).collect();
            if free.is_empty() {
                break;
            }
            let share = budget / free.len() as f64;
            // a source that cannot fit one frame at its rate: its share, lower rate
            if let Some(&i) = free.iter().find(|&&i| fit(&demands[i], share, ovh).is_none()) {
                let t = fft_frame_s(demands[i].fs, demands[i].n);
                out[i] = Some((1, share / (t + ovh)));
                budget -= share;
                continue;
            }
            // the one that leaves most of its share unused keeps what it uses;
            // the rest goes to the others
            let (i, used) = free.iter().map(|&i| (i, fit(&demands[i], share, ovh).unwrap().1)).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            if free.len() > 1 && share - used > 0.01 {
                out[i] = Some((fit(&demands[i], share, ovh).unwrap().0, demands[i].fps));
                budget -= used;
                continue;
            }
            for &i in &free {
                out[i] = Some((fit(&demands[i], share, ovh).unwrap().0, demands[i].fps));
            }
        }
        out.into_iter().map(|x| x.unwrap()).collect()
    }

    /// Set the active sources (those with subscribers); new ones are due now.
    pub fn update(&mut self, now: f64, active: &[Demand]) {
        self.entries.retain(|e| active.iter().any(|d| d.key == e.d.key));
        for d in active {
            match self.entries.iter_mut().find(|e| e.d.key == d.key) {
                Some(e) => {
                    if e.d.fps != d.fps {
                        // a new rate applies from the next frame
                        e.due = e.due.min(now + 1.0 / d.fps);
                    }
                    e.d = *d;
                }
                None => self.entries.push(Entry {
                    d: *d,
                    navg: 1,
                    fps: d.fps,
                    due: now,
                    last_run: f64::NEG_INFINITY,
                    done: VecDeque::new(),
                    since: now,
                    busy_s: VecDeque::new(),
                }),
            }
        }
        self.reallocate();
    }

    fn reallocate(&mut self) {
        self.planned_ovh = self.overhead_s.max(1e-5);
        let d: Vec<Demand> = self.entries.iter().map(|e| e.d).collect();
        for (e, (navg, fps)) in self.entries.iter_mut().zip(Self::allocate(&d, self.overhead_s)) {
            e.navg = navg;
            e.fps = fps;
        }
    }

    pub fn is_idle(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn active(&self) -> Vec<SrcKey> {
        self.entries.iter().map(|e| e.d.key).collect()
    }

    /// What to run now.
    pub fn pick(&self, now: f64) -> Pick {
        let due = self.entries.iter().filter(|e| e.due <= now).min_by(|a, b| a.due.total_cmp(&b.due).then(a.last_run.total_cmp(&b.last_run)));
        match due {
            Some(e) => Pick::Run { key: e.d.key, navg: e.navg },
            None => Pick::Wait(self.entries.iter().map(|e| e.due).fold(f64::INFINITY, f64::min)),
        }
    }

    /// An average of `key` that started at `start` finished at `now`
    /// (`ok`: a frame was produced).
    pub fn done(&mut self, key: SrcKey, start: f64, now: f64, ok: bool) {
        let Some(e) = self.entries.iter_mut().find(|e| e.d.key == key) else { return };
        let period = 1.0 / e.fps;
        e.last_run = now;
        e.due += period;
        // a little late: catch up (a long frame of another source delays
        // this one); further behind: start again from now
        if e.due < now - CATCH_UP_S.max(2.0 * period) {
            e.due = now;
        }
        if ok {
            // the overhead beyond the averaging itself (EWMA); re-plan when it
            // moved by more than 10 %
            let ovh = (now - start - e.navg as f64 * fft_frame_s(e.d.fs, e.d.n)).clamp(0.0, 0.05);
            self.overhead_s += 0.05 * (ovh - self.overhead_s);
            if (self.overhead_s / self.planned_ovh - 1.0).abs() > 0.1 {
                self.reallocate();
            }
        }
        let Some(e) = self.entries.iter_mut().find(|e| e.d.key == key) else { return };
        if ok {
            e.done.push_back(now);
        }
        e.busy_s.push_back((start, now));
        while e.done.front().is_some_and(|&t| t < now - RATE_WINDOW_S) {
            e.done.pop_front();
        }
        while e.busy_s.front().is_some_and(|&(_, t)| t < now - RATE_WINDOW_S) {
            e.busy_s.pop_front();
        }
    }

    /// Target and achieved rate, NAVG and FFT load per active source.
    pub fn stats(&self, now: f64) -> Vec<(SrcKey, SrcStats)> {
        self.entries
            .iter()
            .map(|e| {
                let win = (now - e.since).clamp(1e-3, RATE_WINDOW_S);
                let n = e.done.iter().filter(|&&t| t >= now - win).count();
                let busy: f64 = e.busy_s.iter().map(|&(a, b)| b.min(now) - a.max(now - win)).filter(|x| *x > 0.0).sum();
                (e.d.key, SrcStats { fps_target: e.d.fps, fps_sched: e.fps, fps: n as f64 / win, navg: e.navg, load: busy / win })
            })
            .collect()
    }

    /// NAVG of a source now.
    pub fn navg(&self, key: SrcKey) -> Option<u32> {
        self.entries.iter().find(|e| e.d.key == key).map(|e| e.navg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the scheduler on a simulated clock: an average takes navg x T
    /// plus `overhead` (register writes, result read). Returns the stats
    /// after `secs` and the largest gap between two frames of each source.
    #[allow(clippy::type_complexity)]
    fn simulate(active: &[Demand], secs: f64, overhead: f64) -> (Vec<(SrcKey, SrcStats)>, Vec<(SrcKey, f64)>) {
        let mut s = Scheduler::new();
        let mut t = 0.0;
        s.update(t, active);
        let mut last: Vec<(SrcKey, f64, f64)> = active.iter().map(|d| (d.key, f64::NAN, 0.0)).collect();
        while t < secs {
            match s.pick(t) {
                Pick::Run { key, navg } => {
                    let d = active.iter().find(|d| d.key == key).unwrap();
                    let start = t;
                    t += navg as f64 * fft_frame_s(d.fs, d.n) + overhead;
                    s.done(key, start, t, true);
                    let l = last.iter_mut().find(|l| l.0 == key).unwrap();
                    if t > 5.0 && !l.1.is_nan() {
                        l.2 = f64::max(l.2, t - l.1);
                    }
                    l.1 = t;
                }
                Pick::Wait(u) => {
                    assert!(u > t);
                    t = u;
                }
            }
        }
        (s.stats(t), last.into_iter().map(|l| (l.0, l.2)).collect())
    }

    fn get(v: &[(SrcKey, SrcStats)], k: SrcKey) -> SrcStats {
        v.iter().find(|x| x.0 == k).unwrap().1
    }

    const WIDE: Demand = Demand { key: SrcKey::Wide, fps: 30.0, fs: 12e6, n: 4096 };
    const OVERVIEW: Demand = Demand { key: SrcKey::Overview, fps: 30.0, fs: 600e3, n: 4096 };
    const ZOOM: Demand = Demand { key: SrcKey::Zoom(1), fps: 11.0, fs: 48e3, n: 4096 };

    #[test]
    fn navg_shares() {
        // alone (2 ms overhead per frame): (0.95 / fps - 2 ms) / T
        assert_eq!(Scheduler::navg_for(&Demand { fps: 15.0, ..WIDE }, 1), 70);
        assert_eq!(Scheduler::navg_for(&WIDE, 1), 33);
        assert_eq!(Scheduler::navg_for(&OVERVIEW, 1), 4);
        // wideband and overview at 30 fps: the overview takes NAVG 1 (9.4 ms
        // a frame), the wideband view the rest
        let a = Scheduler::allocate(&[WIDE, OVERVIEW], 2e-3);
        assert_eq!(a, vec![(23, 30.0), (1, 30.0)]);
        // with a zoom: it gets a third at a lower rate, the others still 30 fps
        let a = Scheduler::allocate(&[WIDE, OVERVIEW, ZOOM], 2e-3);
        assert_eq!((a[0].1, a[1].1), (30.0, 30.0));
        assert!(a[0].0 >= 10 && a[1].0 == 1, "{a:?}");
        assert!(a[2].0 == 1 && a[2].1 < 4.0, "{a:?}");
    }

    #[test]
    fn frame_time_per_length() {
        for (n, us) in [(4096, 535.0), (2048, 248.0), (1024, 114.0), (512, 53.0)] {
            let t = (fft_frame_s(1e12, n) * 1e6 - us).abs();
            assert!(t < 3.0, "N {n}: {} us", fft_frame_s(1e12, n) * 1e6);
        }
        // the overview at N = 1024: 1.82 ms a frame, NAVG 4x that of 4096
        assert!((fft_frame_s(600e3, 1024) - 1.82e-3).abs() < 2e-5);
        let o1k = Demand { n: 1024, ..OVERVIEW };
        let a = Scheduler::allocate(&[WIDE, o1k], 2e-3);
        assert_eq!(a[1].1, 30.0);
        assert!(a[1].0 >= 4, "{a:?}");
        // a 48 kS/s channel at N = 1024: 21.45 ms, 30 fps would fit alone
        let z = Demand { key: SrcKey::Zoom(0), fps: 30.0, fs: 48e3, n: 1024 };
        assert!((fft_frame_s(48e3, 1024) - 21.45e-3).abs() < 1e-4);
        assert_eq!(Scheduler::allocate(&[z], 2e-3), vec![(1, 30.0)]);
    }

    #[test]
    fn single_source_reaches_its_rate() {
        let (st, gap) = simulate(&[WIDE], 20.0, 2e-3);
        let w = get(&st, SrcKey::Wide);
        assert!((w.fps - 30.0).abs() < 0.5, "{w:?}");
        assert!(w.load < 0.96);
        assert!(gap[0].1 < 1.0 / 30.0 + 1e-3, "{gap:?}");
    }

    #[test]
    fn two_sources_both_reach_30_fps() {
        let (st, gap) = simulate(&[WIDE, OVERVIEW], 20.0, 2e-3);
        let w = get(&st, SrcKey::Wide);
        let o = get(&st, SrcKey::Overview);
        eprintln!("wide {w:?}\noverview {o:?}");
        assert!((w.fps - 30.0).abs() < 0.5, "{w:?}");
        assert!((o.fps - 30.0).abs() < 0.5, "{o:?}");
        assert_eq!((w.navg, o.navg), (23, 1));
        assert!(w.load + o.load < 0.97);
        // jitter: at most the other source's average late
        for (k, g) in gap {
            assert!(g < 1.0 / 30.0 + 0.03, "{k:?} gap {g}");
        }
    }

    #[test]
    fn zoom_is_slow_but_does_not_starve_the_others() {
        let (st, _) = simulate(&[WIDE, OVERVIEW, ZOOM], 30.0, 2e-3);
        let w = get(&st, SrcKey::Wide);
        let o = get(&st, SrcKey::Overview);
        let z = get(&st, SrcKey::Zoom(1));
        eprintln!("wide {w:?}\noverview {o:?}\nzoom {z:?}");
        assert!(w.fps > 28.0 && o.fps > 28.0, "{w:?} {o:?}");
        // one 48 kS/s frame is 86 ms: it gets a third of the time
        assert!(z.fps > 3.0 && z.fps < 4.0, "{z:?}");
        assert!(w.load + o.load + z.load < 1.0);
    }

    #[test]
    fn overloaded_sources_share_fairly() {
        // two zooms at 10 fps each cannot both fit (2 x 0.86 s/s): equal rates
        let z0 = Demand { key: SrcKey::Zoom(0), fps: 10.0, fs: 48e3, n: 4096 };
        let z1 = Demand { key: SrcKey::Zoom(1), fps: 10.0, fs: 48e3, n: 4096 };
        let (st, _) = simulate(&[z0, z1], 30.0, 2e-3);
        let (a, b) = (get(&st, SrcKey::Zoom(0)), get(&st, SrcKey::Zoom(1)));
        assert!((a.fps - b.fps).abs() < 0.5, "{a:?} {b:?}");
        assert!(a.fps > 5.0, "{a:?}");
    }

    #[test]
    fn sources_come_and_go() {
        let mut s = Scheduler::new();
        s.update(0.0, &[WIDE]);
        assert_eq!(s.pick(0.0), Pick::Run { key: SrcKey::Wide, navg: 33 });
        s.done(SrcKey::Wide, 0.0, 0.03, true);
        assert!(matches!(s.pick(0.03), Pick::Wait(t) if (t - 1.0 / 30.0).abs() < 1e-9));
        s.update(0.03, &[WIDE, OVERVIEW]);
        assert_eq!(s.pick(0.03), Pick::Run { key: SrcKey::Overview, navg: 1 });
        assert_eq!(s.navg(SrcKey::Wide), Some(23));
        s.update(0.1, &[OVERVIEW]);
        assert_eq!(s.active(), vec![SrcKey::Overview]);
        assert_eq!(s.navg(SrcKey::Overview), Some(4));
        s.update(0.2, &[]);
        assert!(s.is_idle());
        assert_eq!(s.pick(0.2), Pick::Wait(f64::INFINITY));
    }

    #[test]
    fn measured_overhead_replans() {
        let mut s = Scheduler::new();
        s.update(0.0, &[WIDE]);
        // frames take 33 x 0.874 ms + 6 ms: the overhead estimate follows
        let mut t = 0.0;
        for _ in 0..200 {
            let start = t;
            let n = s.navg(SrcKey::Wide).unwrap();
            t += n as f64 * fft_frame_s(12e6, 4096) + 6e-3;
            s.done(SrcKey::Wide, start, t, true);
        }
        assert!((s.overhead_s - 6e-3).abs() < 1e-4, "{}", s.overhead_s);
        assert_eq!(s.navg(SrcKey::Wide), Some(29));
    }
}
