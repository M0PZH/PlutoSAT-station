//! A simulated iqtx core for host tests and `plutosatd --sim`. It plays
//! its ring at the input rate in real time (the "DAC") and puts what it
//! plays on the simulated air: [`TxLoop`] holds the last seconds of the
//! transmitted baseband with its band time, IF and level, and the
//! simulated nbiq core ([`crate::nb::fake::FakeNbiq`]) adds it to every
//! channel it generates. So the narrowband receiver (sessions, zoom,
//! overview, the FT8 decoder) hears the transmitter as a transponder
//! would return it: at IF = TX RF + `xpdr_offset_hz` − LNB LO, at the
//! level TX full scale − attenuation − `loss_db` (dBFS of the receiver).

use super::driver::{IqTxHw, IqTxSetup, IqTxStatus};
use crate::nb::band::FS_AMP;
use crate::radio::Radio;
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Seconds of transmitted baseband the loop keeps.
const LOOP_KEEP_S: f64 = 3.0;
/// The simulated path delay (the core is advanced only when the driver
/// calls it, every few ms: the receiver must not get ahead of it). QO-100
/// itself adds about 250 ms; the simulation keeps it short.
pub const LOOP_DELAY_S: f64 = 0.05;

struct Chunk {
    t0: f64,
    rate: f64,
    if_hz: f64,
    /// Amplitude of a full-scale sample in the receiver's int16 units.
    amp: f32,
    x: Vec<[f32; 2]>,
}

impl Chunk {
    fn t1(&self) -> f64 {
        self.t0 + self.x.len() as f64 / self.rate
    }
}

/// The transmitted signal on the simulated air, by band time (seconds
/// since the band's start: the clock of the simulated nbiq core).
pub struct TxLoop {
    t0: Instant,
    chunks: Mutex<VecDeque<Chunk>>,
}

impl TxLoop {
    pub fn new(t0: Instant) -> Arc<TxLoop> {
        Arc::new(TxLoop { t0, chunks: Mutex::new(VecDeque::new()) })
    }

    /// Band time now.
    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Samples (full scale 1.0) played from band time `t0` at `rate`,
    /// baseband 0 Hz at `if_hz` at the receiver, full scale = `amp`.
    pub fn push(&self, t0: f64, rate: f64, if_hz: f64, amp: f32, x: Vec<[f32; 2]>) {
        let mut c = self.chunks.lock().unwrap();
        let now = self.now();
        while c.front().is_some_and(|f| f.t1() < now - LOOP_KEEP_S) {
            c.pop_front();
        }
        if !x.is_empty() {
            c.push_back(Chunk { t0, rate, if_hz, amp, x });
        }
    }

    /// Whether anything was transmitted after band time `t`.
    pub fn active_after(&self, t: f64) -> bool {
        self.chunks.lock().unwrap().back().is_some_and(|c| c.t1() > t)
    }

    /// Add the transmitted signal to `out` (interleaved int16 I, Q of a
    /// channel centred at `centre_hz`, rate `fout`, first sample at band
    /// time `t_first`).
    pub fn add(&self, centre_hz: f64, fout: f64, t_first: f64, out: &mut [i16]) {
        let n = out.len() / 2;
        if n == 0 {
            return;
        }
        let t_last = t_first + (n - 1) as f64 / fout;
        let c = self.chunks.lock().unwrap();
        for ch in c.iter() {
            if ch.t1() < t_first || ch.t0 > t_last {
                continue;
            }
            let df = ch.if_hz - centre_hz;
            // outside the channel (its filter): nothing to add
            if df.abs() > 0.5 * fout + 4000.0 {
                continue;
            }
            let k0 = (((ch.t0 - t_first) * fout).ceil().max(0.0)) as usize;
            let k1 = ((((ch.t1() - t_first) * fout).ceil()) as usize).min(n);
            for k in k0..k1 {
                let t = t_first + k as f64 / fout;
                let pos = (t - ch.t0) * ch.rate;
                let i = pos.floor() as usize;
                if i >= ch.x.len() {
                    break;
                }
                let f = (pos - i as f64) as f32;
                let a = ch.x[i];
                let b = ch.x.get(i + 1).copied().unwrap_or(a);
                let v = [a[0] + f * (b[0] - a[0]), a[1] + f * (b[1] - a[1])];
                let ph = 2.0 * PI * (df * t).fract();
                let (s, co) = (ph.sin() as f32, ph.cos() as f32);
                let re = (v[0] * co - v[1] * s) * ch.amp;
                let im = (v[0] * s + v[1] * co) * ch.amp;
                out[2 * k] = (out[2 * k] as f32 + re).round().clamp(-32768.0, 32767.0) as i16;
                out[2 * k + 1] = (out[2 * k + 1] as f32 + im).round().clamp(-32768.0, 32767.0) as i16;
            }
        }
    }
}

/// Where the simulated transponder puts the signal and how loud.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopParams {
    /// Receiver IF = TX RF + this (QO-100 NB: 8089.5 MHz − LNB LO).
    pub if_shift_hz: f64,
    /// TX full scale at 0 dB attenuation reaches the receiver at −loss dBFS.
    pub loss_db: f64,
}

struct State {
    running: bool,
    rate: f64,
    cap: usize,
    nco_hz: f64,
    gain: f64,
    ring: VecDeque<[i16; 2]>,
    last: Instant,
    frac: f64,
    /// Band time of the next sample played.
    play_t: f64,
    st: IqTxStatus,
    was_empty: bool,
}

/// The simulated core (clone: the same device).
#[derive(Clone)]
pub struct FakeIqTx {
    state: Arc<Mutex<State>>,
    lp: Arc<TxLoop>,
    radio: Arc<dyn Radio>,
    pub params: Arc<Mutex<LoopParams>>,
    /// Pretend another process holds the core.
    pub busy: Arc<AtomicBool>,
    open: Arc<AtomicBool>,
}

pub const FAKE_VERSION: u32 = 0x0001_0000;

impl FakeIqTx {
    /// A core at `rate` (48 kS/s) with a ring of `cap` pairs, playing onto
    /// `lp`; the TX LO and attenuation are read from `radio`.
    pub fn new(lp: Arc<TxLoop>, radio: Arc<dyn Radio>, rate: f64, cap: usize, params: LoopParams) -> FakeIqTx {
        FakeIqTx {
            state: Arc::new(Mutex::new(State {
                running: false,
                rate,
                cap,
                nco_hz: 0.0,
                gain: 1.0,
                ring: VecDeque::new(),
                last: Instant::now(),
                frac: 0.0,
                play_t: 0.0,
                st: IqTxStatus { version: FAKE_VERSION, ..Default::default() },
                was_empty: false,
            })),
            lp,
            radio,
            params: Arc::new(Mutex::new(params)),
            busy: Arc::new(AtomicBool::new(false)),
            open: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Open the core (as the board's `iqtx` UIO device: one user).
    pub fn open(&self) -> Result<FakeIqTxHandle, String> {
        if self.busy.load(Ordering::SeqCst) {
            return Err("iqtx is in use by another process (simulated)".into());
        }
        if self.open.swap(true, Ordering::SeqCst) {
            return Err("iqtx is already open".into());
        }
        Ok(FakeIqTxHandle { dev: self.clone() })
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    /// The core is running (the DAC follows it).
    pub fn running(&self) -> bool {
        self.state.lock().unwrap().running
    }

    pub fn nco_hz(&self) -> f64 {
        self.state.lock().unwrap().nco_hz
    }

    pub fn status(&self) -> IqTxStatus {
        self.advance();
        self.state.lock().unwrap().st
    }

    /// Play what the elapsed time consumed.
    fn advance(&self) {
        let mut s = self.state.lock().unwrap();
        let now = Instant::now();
        let dt = (now - s.last).as_secs_f64().min(1.0);
        s.last = now;
        if !s.running {
            return;
        }
        let x = dt * s.rate + s.frac;
        let n = x.floor() as usize;
        s.frac = x - n as f64;
        if n == 0 {
            return;
        }
        let take = n.min(s.ring.len());
        if take < n {
            if !s.was_empty && s.st.read > 0 {
                s.st.underruns += 1;
            }
            s.was_empty = true;
        } else {
            s.was_empty = false;
        }
        let g = s.gain as f32 / 32767.0;
        let mut v: Vec<[f32; 2]> = s.ring.drain(..take).map(|p| [p[0] as f32 * g, p[1] as f32 * g]).collect();
        v.resize(n, [0.0; 2]);
        s.st.read += take as u64;
        let t0 = s.play_t;
        s.play_t += n as f64 / s.rate;
        let (rate, nco) = (s.rate, s.nco_hz);
        drop(s);
        let r = self.radio.tx_state();
        let lo = r["tx_lo_hz"].as_f64().unwrap_or(0.0);
        let atten = r["atten_db"].as_f64().unwrap_or(89.75);
        let p = *self.params.lock().unwrap();
        let amp = (FS_AMP * 10f64.powf((-atten - p.loss_db) / 20.0)) as f32;
        self.lp.push(t0 + LOOP_DELAY_S, rate, lo + nco + p.if_shift_hz, amp, v);
    }
}

/// An open handle (closes on drop).
pub struct FakeIqTxHandle {
    dev: FakeIqTx,
}

impl IqTxHw for FakeIqTxHandle {
    fn rate(&self) -> f64 {
        self.dev.state.lock().unwrap().rate
    }

    fn capacity(&self) -> usize {
        self.dev.state.lock().unwrap().cap
    }

    fn start(&mut self, s: &IqTxSetup) -> Result<(), String> {
        let mut st = self.dev.state.lock().unwrap();
        st.ring.clear();
        st.running = true;
        st.nco_hz = s.nco_hz;
        st.gain = s.gain;
        st.last = Instant::now();
        st.frac = 0.0;
        st.play_t = self.dev.lp.now();
        st.st = IqTxStatus { version: FAKE_VERSION, running: true, ..Default::default() };
        st.was_empty = true;
        Ok(())
    }

    fn write(&mut self, iq: &[i16]) -> Result<usize, String> {
        self.dev.advance();
        let mut st = self.dev.state.lock().unwrap();
        if !st.running {
            return Err("iqtx: not started".into());
        }
        let room = st.cap - st.ring.len();
        let n = (iq.len() / 2).min(room) / 16 * 16;
        st.ring.extend(iq[..2 * n].chunks_exact(2).map(|c| [c[0], c[1]]));
        st.st.written += n as u64;
        Ok(n)
    }

    fn queued(&self) -> usize {
        self.dev.advance();
        self.dev.state.lock().unwrap().ring.len()
    }

    fn set_nco(&mut self, nco_hz: f64) {
        self.dev.advance();
        self.dev.state.lock().unwrap().nco_hz = nco_hz;
    }

    fn set_gain(&mut self, gain: f64) {
        self.dev.advance();
        self.dev.state.lock().unwrap().gain = gain;
    }

    fn status(&self) -> IqTxStatus {
        self.dev.status()
    }

    fn stop(&mut self) {
        self.dev.advance();
        let mut st = self.dev.state.lock().unwrap();
        st.running = false;
        st.st.running = false;
        st.ring.clear();
    }
}

impl Drop for FakeIqTxHandle {
    fn drop(&mut self) {
        self.stop();
        self.dev.open.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::{SimRadio, TxRf};

    #[test]
    fn plays_in_real_time_onto_the_loop() {
        let radio = Arc::new(SimRadio::default());
        radio.tx_apply(&TxRf { fs: 12e6, lo_hz: 2401.25e6, atten_db: 20.0, dac_pl: true }).unwrap();
        let lp = TxLoop::new(Instant::now());
        let dev = FakeIqTx::new(lp.clone(), radio, 48000.0, 48000, LoopParams { if_shift_hz: 8089.5e6 - 9750e6, loss_db: 30.0 });
        let mut h = dev.open().unwrap();
        assert!(dev.open().is_err());
        h.start(&IqTxSetup { fs: 12e6, nco_hz: -1e6, gain: 1.0 }).unwrap();
        // 100 ms of a full-scale carrier
        let iq: Vec<i16> = (0..4800).flat_map(|_| [32767i16, 0]).collect();
        assert_eq!(h.write(&iq).unwrap(), 4800);
        assert!(h.queued() > 4000);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(h.queued(), 0);
        let st = h.status();
        assert_eq!(st.read, 4800);
        // the receiver channel centred on the IF of the carrier hears it at
        // -20 - 30 dBFS
        let if_hz = 2401.25e6 - 1e6 + 8089.5e6 - 9750e6;
        let mut out = vec![0i16; 2 * 480];
        lp.add(if_hz, 48000.0, lp.now() - 0.14 + LOOP_DELAY_S, &mut out);
        let a = (out[400] as f64).hypot(out[401] as f64);
        let want = FS_AMP * 10f64.powf(-50.0 / 20.0);
        assert!((a - want).abs() < 2.0, "{a} vs {want}");
        drop(h);
        assert!(!dev.is_open());
    }
}
