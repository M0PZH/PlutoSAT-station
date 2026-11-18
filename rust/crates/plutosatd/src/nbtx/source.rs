//! What the transmit thread sends, per mode: the microphone's jitter
//! buffer and the SSB modulator, the CW keyer, the FT8 / FT4 scheduler and
//! the tones, at 12 kHz complex baseband; then level, peak limiter and the
//! interpolation to the core's rate ([`Chain`]).
//!
//! Every block is made for the time it will be on air (`t_air`: the
//! system clock's UTC of its first sample at the DAC, from the core's
//! queue), so the FT8 / FT4 transmissions start 0.5 s into their UTC slot
//! however full the ring is.

use super::{NbTxConfig, NbTxMode};
use plutosat_dsp::nbmod::{CwKeyer, Limiter, Sideband, SsbConfig, SsbMod, ToneGen, Upsampler, FS_BB};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex};

type C32 = [f32; 2];

/// Microphone sample rate (the uplink's binary kind 18).
pub const MIC_RATE: f64 = FS_BB;

// ------------------------------------------------------------------ microphone

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct MicStats {
    pub blocks: u64,
    pub samples: u64,
    /// The buffer ran dry while sending (silence inserted, then it fills
    /// to the target again).
    pub underruns: u64,
    /// Samples dropped because the buffer held more than target + 300 ms
    /// (the browser's clock is faster, or a burst after a stall).
    pub dropped: u64,
    pub seq_gaps: u64,
    /// Blocks received while not on air (discarded).
    pub not_on_air: u64,
}

/// The jitter buffer between the uplink and the modulator.
pub struct MicBuf {
    q: VecDeque<f32>,
    target: usize,
    priming: bool,
    last_seq: Option<u32>,
    pub stats: MicStats,
}

impl MicBuf {
    pub fn new(buffer_ms: f64) -> MicBuf {
        MicBuf { q: VecDeque::new(), target: (buffer_ms * 1e-3 * MIC_RATE) as usize, priming: true, last_seq: None, stats: MicStats::default() }
    }

    pub fn set_buffer(&mut self, buffer_ms: f64) {
        self.target = (buffer_ms * 1e-3 * MIC_RATE) as usize;
    }

    fn max(&self) -> usize {
        self.target + (0.3 * MIC_RATE) as usize
    }

    /// Empty the buffer and start the statistics over (at the start of a
    /// transmission: blocks between two are not pushed, so the sequence
    /// continues from the next one received, and the counters describe
    /// this transmission).
    pub fn clear(&mut self) {
        self.q.clear();
        self.priming = true;
        self.last_seq = None;
        self.stats = MicStats::default();
    }

    /// Audio held, ms.
    pub fn level_ms(&self) -> f64 {
        self.q.len() as f64 / MIC_RATE * 1e3
    }

    /// A block from the uplink (int16 mono, 12 kHz).
    pub fn push(&mut self, seq: u32, samples: &[i16]) {
        if let Some(l) = self.last_seq {
            if seq != l.wrapping_add(1) {
                self.stats.seq_gaps += 1;
            }
        }
        self.last_seq = Some(seq);
        self.stats.blocks += 1;
        self.stats.samples += samples.len() as u64;
        self.q.extend(samples.iter().map(|&s| s as f32 / 32768.0));
        if self.q.len() > self.max() {
            let n = self.q.len() - self.target;
            self.q.drain(..n);
            self.stats.dropped += n as u64;
        }
    }

    /// `n` samples for the modulator (silence while filling up).
    pub fn pull(&mut self, n: usize, out: &mut Vec<f32>) {
        if self.priming {
            if self.q.len() >= self.target.max(1) {
                self.priming = false;
            } else {
                out.extend(std::iter::repeat_n(0.0, n));
                return;
            }
        }
        let k = n.min(self.q.len());
        out.extend(self.q.drain(..k));
        if k < n {
            self.stats.underruns += 1;
            self.priming = true;
            out.extend(std::iter::repeat_n(0.0, n - k));
        }
    }
}

// ------------------------------------------------------------------ FT8 / FT4

/// One transmission in progress.
struct Cur {
    /// UTC of its slot's boundary, s.
    slot_t: f64,
    /// UTC of its first sample, s.
    t0: f64,
    text: String,
    wave: Arc<Vec<C32>>,
    /// The next sample of `wave` to send: the transmission is played
    /// sample by sample from its start (the blocks' `t0` only find the
    /// start; it jitters with the ring fill and would repeat or skip
    /// samples, i.e. phase jumps, if it indexed the waveform).
    next: usize,
    /// Halting: the ramp-down position.
    halt: Option<usize>,
}

/// A waveform made ahead of its transmission: making one takes longer
/// than the ring's lead (tens of ms on the board's ARM), so it must not be
/// made at the start of a slot in the transmit thread.
pub struct Ft8Wave {
    mode: plutosat_ft8::Mode,
    text: String,
    audio_hz: f64,
    wave: Arc<Vec<C32>>,
}

impl Ft8Wave {
    pub fn new(mode: plutosat_ft8::Mode, text: &str, audio_hz: f64) -> Result<Ft8Wave, String> {
        Ok(Ft8Wave { mode, text: text.to_string(), audio_hz, wave: Arc::new(ft8_wave(mode, text, audio_hz)?) })
    }

    fn is_for(&self, mode: plutosat_ft8::Mode, text: &str, audio_hz: f64) -> bool {
        self.mode == mode && self.text == text && self.audio_hz == audio_hz
    }
}

/// The FT8 / FT4 scheduler: sends `text` in every slot of `parity` (even:
/// the slots that start at :00 / :30 for FT8, i.e. UTC / period even)
/// while enabled, 0.5 s after the slot boundary (or up to a tenth of a
/// slot late when enabled during the slot's start), tone 0 at `audio_hz`.
pub struct Ft8Tx {
    pub mode: plutosat_ft8::Mode,
    pub audio_hz: f64,
    pub text: Option<String>,
    /// 0: even slots, 1: odd slots.
    pub parity: u8,
    pub enabled: bool,
    cur: Option<Cur>,
    /// The waveform of the next transmission, made ahead ([`Ft8Wave`]).
    prepared: Option<Ft8Wave>,
    pub sent: u64,
    events: Vec<Value>,
}

/// Ramp at a halt, samples (5 ms).
const HALT_RAMP: usize = 60;

/// Pack `text` (checks that it can be sent), returning its normalised form.
pub fn ft8_check(mode: plutosat_ft8::Mode, text: &str) -> Result<String, String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    if t.is_empty() {
        return Err("empty message".into());
    }
    plutosat_ft8::encode(mode, &t, &mut Default::default()).map_err(|e| format!("cannot encode '{t}': {e}"))?;
    Ok(t)
}

/// The complex baseband (12 kHz) of one transmission, tone 0 at `audio_hz`.
pub fn ft8_wave(mode: plutosat_ft8::Mode, text: &str, audio_hz: f64) -> Result<Vec<C32>, String> {
    let (_, tones) = plutosat_ft8::encode(mode, text, &mut Default::default()).map_err(|e| e.to_string())?;
    let pulse = plutosat_ft8::wave::gfsk_pulse(mode.symbol_samples(), mode.bt() as f64);
    let g = plutosat_ft8::wave::PhaseGen::new(mode, &tones, &pulse);
    Ok((0..g.len())
        .map(|i| {
            let cyc = (audio_hz * i as f64 / FS_BB + g.phase(i)).fract();
            let p = 2.0 * PI * cyc;
            let e = g.envelope(i);
            [e * p.cos() as f32, e * p.sin() as f32]
        })
        .collect())
}

impl Ft8Tx {
    pub fn new(mode: plutosat_ft8::Mode, audio_hz: f64) -> Ft8Tx {
        Ft8Tx { mode, audio_hz, text: None, parity: 0, enabled: false, cur: None, prepared: None, sent: 0, events: Vec::new() }
    }

    /// Offer a waveform made outside the transmit thread (used when it
    /// matches the mode, text and audio offset at the start).
    pub fn offer(&mut self, w: Ft8Wave) {
        self.prepared = Some(w);
    }

    /// The waveform for (mode, text, audio_hz): the prepared one, or made
    /// now.
    fn wave_for(&mut self, text: &str) -> Result<Arc<Vec<C32>>, String> {
        if !self.prepared.as_ref().is_some_and(|w| w.is_for(self.mode, text, self.audio_hz)) {
            self.prepared = Some(Ft8Wave::new(self.mode, text, self.audio_hz)?);
        }
        Ok(self.prepared.as_ref().unwrap().wave.clone())
    }

    /// Change mode (FT8 / FT4) or audio offset: a transmission in progress
    /// is halted.
    pub fn set_mode(&mut self, mode: plutosat_ft8::Mode, audio_hz: f64) {
        if mode != self.mode {
            self.text = None;
            self.enabled = false;
            self.halt();
        } else if audio_hz != self.audio_hz {
            self.halt();
        }
        self.mode = mode;
        self.audio_hz = audio_hz;
    }

    /// Stop a transmission in progress (5 ms ramp) and disable.
    pub fn halt(&mut self) {
        self.enabled = false;
        if let Some(c) = self.cur.as_mut() {
            c.halt.get_or_insert(0);
        }
    }

    /// The transmitter stopped (release, off): end a transmission in
    /// progress now (its `nbtx.ft8_done`, not complete, is queued at once,
    /// not left for the next fill: that may be the next controller's) and
    /// disable.
    pub fn abort(&mut self) {
        self.enabled = false;
        if let Some(c) = self.cur.take() {
            self.events.push(json!({"type": "nbtx.ft8_done", "slot": c.slot_t, "text": c.text, "complete": false}));
        }
    }

    /// Transmitting now (in its slot).
    pub fn transmitting(&self) -> bool {
        self.cur.is_some()
    }

    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    fn period(&self) -> f64 {
        self.mode.slot_time() as f64
    }

    /// The next slot boundary (UTC, s) at or after `t` it would send in,
    /// or None when disabled.
    pub fn next_slot(&self, t: f64) -> Option<f64> {
        if !self.enabled || self.text.is_none() {
            return None;
        }
        let p = self.period();
        let mut k = (t / p).ceil() as i64;
        if k.rem_euclid(2) != self.parity as i64 {
            k += 1;
        }
        Some(k as f64 * p)
    }

    pub fn json(&self, now: f64) -> Value {
        json!({
            "mode": self.mode.name(), "enabled": self.enabled, "text": self.text, "parity": if self.parity == 0 { "even" } else { "odd" },
            "audio_hz": self.audio_hz, "transmitting": self.cur.as_ref().map(|c| json!({"slot": c.slot_t, "text": c.text, "dt": crate::util::round(c.t0 - c.slot_t - 0.5, 3)})),
            "next_slot": self.next_slot(now), "sent": self.sent,
        })
    }

    /// Fill `n` samples whose first one is on air at UTC `t0`; true when
    /// any of them is not silent.
    pub fn fill(&mut self, t0: f64, n: usize, out: &mut Vec<C32>) -> bool {
        let p = self.period();
        let late_max = p / 10.0;
        let mut active = false;
        // between transmissions: make the next one's waveform now (in the
        // silence: a late block here is only a late block of zeros)
        if self.cur.is_none() && self.enabled {
            if let Some(text) = self.text.clone() {
                if let Err(e) = self.wave_for(&text) {
                    self.enabled = false;
                    self.events.push(json!({"type": "error", "code": "invalid", "message": format!("FT8: {e}")}));
                }
            }
        }
        for k in 0..n {
            let t = t0 + k as f64 / FS_BB;
            if self.cur.is_none() && self.enabled {
                if let Some(text) = self.text.clone() {
                    let slot = (t / p).floor();
                    let pos = t - slot * p - 0.5;
                    if (slot as i64).rem_euclid(2) == self.parity as i64 && (0.0..late_max).contains(&pos) {
                        match self.wave_for(&text) {
                            Ok(wave) => {
                                self.sent += 1;
                                self.events.push(json!({"type": "nbtx.ft8_tx", "slot": slot * p, "mode": self.mode.name(),
                                    "text": text, "audio_hz": self.audio_hz, "dt": crate::util::round(pos, 3), "start": crate::util::round(t, 3)}));
                                self.cur = Some(Cur { slot_t: slot * p, t0: t, text, wave, next: 0, halt: None });
                            }
                            Err(e) => {
                                self.enabled = false;
                                self.events.push(json!({"type": "error", "code": "invalid", "message": format!("FT8: {e}")}));
                            }
                        }
                    }
                }
            }
            let mut v = [0.0f32; 2];
            if let Some(c) = self.cur.as_mut() {
                let i = c.next;
                c.next += 1;
                let done = match c.halt.as_mut() {
                    Some(h) if *h >= HALT_RAMP => true,
                    _ => i >= c.wave.len(),
                };
                if done {
                    let complete = c.halt.is_none();
                    self.events.push(json!({"type": "nbtx.ft8_done", "slot": c.slot_t, "text": c.text, "complete": complete}));
                    self.cur = None;
                } else {
                    let g = match c.halt.as_mut() {
                        Some(h) => {
                            *h += 1;
                            (0.5 + 0.5 * (PI * *h as f64 / HALT_RAMP as f64).cos()) as f32
                        }
                        None => 1.0,
                    };
                    let w = c.wave[i];
                    v = [w[0] * g, w[1] * g];
                    active = true;
                }
            }
            out.push(v);
        }
        active
    }
}

// ------------------------------------------------------------------ the chain

/// The shared inputs of the modulators (the WebSocket side writes them).
pub struct Inputs {
    pub mic: Mutex<MicBuf>,
    pub cw: Mutex<CwKeyer>,
    pub ft8: Mutex<Ft8Tx>,
}

impl Inputs {
    pub fn new(c: &NbTxConfig) -> Inputs {
        let fm = c.mode.ft8_mode().unwrap_or(plutosat_ft8::Mode::Ft8);
        Inputs {
            mic: Mutex::new(MicBuf::new(c.mic_buffer_ms)),
            cw: Mutex::new(CwKeyer::new(c.cw_wpm, c.cw_rise_ms, FS_BB).unwrap_or_else(|_| CwKeyer::new(20.0, 5.0, FS_BB).unwrap())),
            ft8: Mutex::new(Ft8Tx::new(fm, c.ft8_audio_hz)),
        }
    }

    /// Follow a new configuration (speeds, offsets; the mode).
    pub fn configure(&self, c: &NbTxConfig) {
        self.mic.lock().unwrap().set_buffer(c.mic_buffer_ms);
        let _ = self.cw.lock().unwrap().set_speed(c.cw_wpm, c.cw_rise_ms);
        if let Some(m) = c.mode.ft8_mode() {
            self.ft8.lock().unwrap().set_mode(m, c.ft8_audio_hz);
        } else {
            self.ft8.lock().unwrap().halt();
        }
    }
}

/// Levels of the last status period.
#[derive(Debug, Clone, Copy, Default)]
pub struct Levels {
    /// Microphone peak x gain (1.0 = full scale; above: clipped).
    pub mic_peak: f32,
    /// Output peak, relative to full scale.
    pub out_peak: f32,
    /// Limiter gain reduction, dB.
    pub limit_db: f32,
    /// Compressor gain, dB.
    pub comp_db: f32,
}

pub struct Chain {
    pub mode: NbTxMode,
    ssb: Option<SsbMod>,
    tone: Option<ToneGen>,
    lim: Limiter,
    up: Option<Upsampler>,
    factor: usize,
    scale: f32,
    bb: Vec<C32>,
    hi: Vec<C32>,
    audio: Vec<f32>,
    env: Vec<f32>,
    out_peak: f32,
}

impl Chain {
    /// The chain for `c` at the core's `rate` (12 or 48 kS/s).
    pub fn new(c: &NbTxConfig, rate: f64) -> Result<Chain, String> {
        let factor = (rate / FS_BB).round() as usize;
        if !(factor == 1 || factor == 4) || (factor as f64 * FS_BB - rate).abs() > 1e-6 {
            return Err(format!("the transmitter core runs at {rate} S/s: 12000 or 48000 supported"));
        }
        let mut ch = Chain {
            mode: c.mode,
            ssb: None,
            tone: None,
            lim: Limiter::new(FS_BB, 2.0, 200.0),
            up: (factor == 4).then(Upsampler::new),
            factor,
            scale: 1.0,
            bb: Vec::new(),
            hi: Vec::new(),
            audio: Vec::new(),
            env: Vec::new(),
            out_peak: 0.0,
        };
        ch.configure(c)?;
        Ok(ch)
    }

    /// Live settings (the mode stays).
    pub fn configure(&mut self, c: &NbTxConfig) -> Result<(), String> {
        self.scale = 10f32.powf(c.level_db as f32 / 20.0);
        match c.mode {
            NbTxMode::Usb | NbTxMode::Lsb => {
                let sc = SsbConfig {
                    sideband: if c.mode == NbTxMode::Usb { Sideband::Usb } else { Sideband::Lsb },
                    low_hz: c.ssb_low_hz,
                    high_hz: c.ssb_high_hz,
                    mic_gain_db: c.mic_gain_db,
                    compress_db: c.compress_db,
                };
                if self.ssb.as_ref().map(|s| s.config()) != Some(&sc) {
                    self.ssb = Some(SsbMod::new(sc).map_err(|e| e.0)?);
                }
            }
            NbTxMode::Tone => self.tone = Some(ToneGen::new(&[c.tone_hz]).map_err(|e| e.0)?),
            NbTxMode::TwoTone => self.tone = Some(ToneGen::new(&c.two_tone_hz).map_err(|e| e.0)?),
            _ => {}
        }
        Ok(())
    }

    /// Output samples per 12 kHz sample.
    pub fn factor(&self) -> usize {
        self.factor
    }

    /// Time from a baseband sample to its output sample, s.
    pub fn delay_s(&self) -> f64 {
        self.lim.delay() as f64 / FS_BB + self.up.as_ref().map(|u| u.delay() / (4.0 * FS_BB)).unwrap_or(0.0)
    }

    /// Levels since the last call.
    pub fn take_levels(&mut self) -> Levels {
        let (mic_peak, comp_db) = match self.ssb.as_mut() {
            Some(s) => (s.take_peak(), s.compress_gain_db()),
            None => (0.0, 0.0),
        };
        Levels { mic_peak, out_peak: std::mem::replace(&mut self.out_peak, 0.0), limit_db: self.lim.take_reduction_db(), comp_db }
    }

    /// Make `n` baseband samples (n x factor output pairs, interleaved
    /// int16 into `out`) whose output is on air from UTC `t_air`. Returns
    /// whether the block carries a signal.
    pub fn produce(&mut self, n: usize, t_air: f64, inp: &Inputs, out: &mut Vec<i16>) -> bool {
        self.bb.clear();
        let t_bb = t_air - self.delay_s();
        let active = match self.mode {
            NbTxMode::Usb | NbTxMode::Lsb => {
                self.audio.clear();
                inp.mic.lock().unwrap().pull(n, &mut self.audio);
                if let Some(s) = self.ssb.as_mut() {
                    s.process(&self.audio, &mut self.bb);
                }
                true
            }
            NbTxMode::Cw => {
                self.env.clear();
                let mut k = inp.cw.lock().unwrap();
                let was = !k.idle();
                k.process(n, &mut self.env);
                self.bb.extend(self.env.iter().map(|&e| [e, 0.0]));
                was || !k.idle()
            }
            NbTxMode::Ft8 | NbTxMode::Ft4 => inp.ft8.lock().unwrap().fill(t_bb, n, &mut self.bb),
            NbTxMode::Tone | NbTxMode::TwoTone => {
                if let Some(t) = self.tone.as_mut() {
                    t.process(n, &mut self.bb);
                }
                true
            }
        };
        self.bb.resize(n, [0.0; 2]);
        self.lim.process(&mut self.bb);
        let peak = match self.up.as_mut() {
            Some(u) => {
                self.hi.clear();
                u.process(&self.bb, &mut self.hi);
                plutosat_dsp::nbmod::to_iq16(&self.hi, self.scale, out)
            }
            None => plutosat_dsp::nbmod::to_iq16(&self.bb, self.scale, out),
        };
        self.out_peak = self.out_peak.max(peak);
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_buffer_primes_and_recovers() {
        let mut m = MicBuf::new(50.0);
        let mut o = Vec::new();
        m.push(0, &[1000; 300]);
        m.pull(240, &mut o);
        assert!(o.iter().all(|&v| v == 0.0), "priming: silence");
        m.push(1, &[1000; 300]);
        o.clear();
        m.pull(240, &mut o);
        assert!(o.iter().all(|&v| v > 0.0));
        o.clear();
        m.pull(480, &mut o);
        assert_eq!(m.stats.underruns, 1);
        m.push(5, &[0; 10000]);
        assert_eq!(m.stats.seq_gaps, 1);
        assert!(m.level_ms() <= 50.0 + 1e-9, "{}", m.level_ms());
        assert!(m.stats.dropped > 0);
        // a new transmission: the sequence continues wherever the client is
        // (no gap), the counters start over
        m.clear();
        m.push(40, &[0; 10]);
        assert_eq!((m.stats.seq_gaps, m.stats.underruns, m.stats.blocks), (0, 0, 1));
    }

    #[test]
    fn ft8_scheduled_in_its_slot_and_decodable() {
        let mode = plutosat_ft8::Mode::Ft8;
        let mut f = Ft8Tx::new(mode, 1200.0);
        f.text = Some(ft8_check(mode, "cq  m0abc io91").unwrap());
        assert_eq!(f.text.as_deref(), Some("CQ M0ABC IO91"));
        f.parity = 1;
        f.enabled = true;
        // an odd slot: 1_800_000_015 / 15 = 120_000_001
        let slot = 1_800_000_015.0;
        assert_eq!(f.next_slot(1_800_000_001.0), Some(slot));
        let mut bb = Vec::new();
        // from 0.2 s before the slot to its end, in blocks
        let t0 = slot - 0.2;
        let mut active = Vec::new();
        for b in 0..((15.2 * FS_BB) as usize / 240) {
            active.push(f.fill(t0 + (b * 240) as f64 / FS_BB, 240, &mut bb));
        }
        let ev = f.take_events();
        assert_eq!(ev[0]["type"], "nbtx.ft8_tx");
        assert_eq!(ev[0]["slot"], slot);
        assert_eq!(ev[0]["dt"], 0.0);
        assert_eq!(ev[1]["type"], "nbtx.ft8_done");
        assert_eq!(ev[1]["complete"], true);
        assert_eq!(f.sent, 1);
        // the first non-zero sample 0.5 s into the slot
        let first = bb.iter().position(|v| v[0] != 0.0 || v[1] != 0.0).unwrap();
        assert!(((first as f64 / FS_BB) - 0.7).abs() < 1e-3, "{}", first as f64 / FS_BB);
        // decode the USB audio (the real part) of the slot
        let audio: Vec<f32> = bb[(0.2 * FS_BB) as usize..].iter().map(|v| v[0] * 0.1).take(180_000).collect();
        let mut dec = plutosat_ft8::Decoder::new(plutosat_ft8::DecoderConfig::new(mode));
        let d = dec.decode(&audio, slot as i64);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].message.text, "CQ M0ABC IO91");
        assert!((d[0].freq_hz - 1200.0).abs() < 3.0);
        assert!(d[0].dt.abs() < 0.05);
        // even slots are left alone
        bb.clear();
        assert!(!f.fill(slot + 15.0, 12000, &mut bb));
    }

    #[test]
    fn ft8_halt_and_late_start() {
        let mode = plutosat_ft8::Mode::Ft4;
        let mut f = Ft8Tx::new(mode, 1000.0);
        f.text = Some("CQ M0ABC IO91".into());
        f.enabled = true;
        // slot 0 (even) of FT4 at 1_800_000_000; enabled 0.3 s late: starts at once
        let mut bb = Vec::new();
        assert!(f.fill(1_800_000_000.8, 1200, &mut bb));
        let ev = f.take_events();
        assert_eq!(ev[0]["dt"], 0.3);
        f.halt();
        bb.clear();
        f.fill(1_800_000_000.9, 1200, &mut bb);
        assert!(bb[100..].iter().all(|v| v[0] == 0.0 && v[1] == 0.0));
        assert_eq!(f.take_events()[0]["complete"], false);
        assert!(!f.enabled);
        // later than a tenth of a slot: waits for the next even slot
        f.enabled = true;
        bb.clear();
        assert!(!f.fill(1_800_000_007.5 + 7.5 + 1.3, 1200, &mut bb));
        // stopped while sending: its end is reported at once, nothing left behind
        f.enabled = true;
        bb.clear();
        assert!(f.fill(1_800_000_015.0 + 0.5, 1200, &mut bb));
        f.take_events();
        f.abort();
        assert_eq!(f.take_events()[0]["complete"], false);
        assert!(!f.transmitting() && !f.enabled);
        bb.clear();
        assert!(!f.fill(1_800_000_015.0 + 0.6, 1200, &mut bb));
        assert!(f.take_events().is_empty());
        assert!(ft8_check(mode, "").is_err());
        assert!(ft8_check(mode, "THIS IS FAR TOO LONG A FREE TEXT").is_err());
    }

    #[test]
    fn chain_levels_and_rate() {
        let c = NbTxConfig { mode: NbTxMode::Tone, level_db: -6.0, ..Default::default() };
        let inp = Inputs::new(&c);
        let mut ch = Chain::new(&c, 48000.0).unwrap();
        let mut out = Vec::new();
        assert!(ch.produce(1200, 0.0, &inp, &mut out));
        assert_eq!(out.len(), 2 * 4800);
        // (the onset rings in the interpolator; the core ramps the start)
        ch.take_levels();
        assert!(ch.produce(1200, 0.1, &inp, &mut out));
        let peak = ch.take_levels().out_peak;
        assert!((20.0 * peak.log10() - -6.0).abs() < 0.1, "{peak}");
        assert!(Chain::new(&c, 44100.0).is_err());
        // CW: silent until text is queued
        let c = NbTxConfig { mode: NbTxMode::Cw, ..Default::default() };
        let mut ch = Chain::new(&c, 12000.0).unwrap();
        out.clear();
        assert!(!ch.produce(240, 0.0, &inp, &mut out));
        inp.cw.lock().unwrap().push_text("E");
        assert!(ch.produce(240, 0.0, &inp, &mut out));
    }

    /// The blocks' air times jitter with the ring fill (the transmit
    /// thread's clock reads): the transmission must still go out sample by
    /// sample, without repeats or skips (phase jumps: splatter, and an
    /// interpolator overshoot above the set level, seen on the board).
    #[test]
    fn ft8_plays_every_sample_once_with_jittered_blocks() {
        let mode = plutosat_ft8::Mode::Ft8;
        let text = "CQ DL1ABC JO62";
        let c = NbTxConfig { mode: NbTxMode::Ft8, level_db: -1.0, ..Default::default() };
        let inp = Inputs::new(&c);
        {
            let mut f = inp.ft8.lock().unwrap();
            f.offer(Ft8Wave::new(mode, text, c.ft8_audio_hz).unwrap());
            f.text = Some(text.into());
            f.enabled = true;
        }
        let mut f = Ft8Tx::new(mode, c.ft8_audio_hz);
        f.text = Some(text.into());
        f.enabled = true;
        let mut ch = Chain::new(&c, 48000.0).unwrap();
        let (mut out, mut bb) = (Vec::new(), Vec::new());
        let slot = 1_800_000_000.0;
        let mut peak = 0.0f32;
        for b in 0..700 {
            // 20 ms blocks, their start time off by up to +-2.5 ms
            let jitter = (((b * 7919) % 11) as f64 - 5.0) * 0.5e-3;
            let t = slot + 0.3 + b as f64 * 0.02 + jitter;
            out.clear();
            ch.produce(240, t, &inp, &mut out);
            if b > 5 {
                peak = peak.max(ch.take_levels().out_peak);
            }
            f.fill(t, 240, &mut bb);
        }
        assert_eq!((inp.ft8.lock().unwrap().sent, f.sent), (1, 1));
        assert!(20.0 * peak.log10() < -0.95, "output peak {} dBFS (level -1)", 20.0 * peak.log10());
        // the waveform from its first sample, contiguous
        let wave = ft8_wave(mode, text, c.ft8_audio_hz).unwrap();
        let first = bb.iter().position(|v| v[0] != 0.0 || v[1] != 0.0).unwrap();
        assert!(bb[first..first + wave.len() - 1] == wave[1..], "every sample once, in order");
    }
}
