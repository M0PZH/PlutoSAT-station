//! One user channel's processing on the ARM: 48 kS/s int16 IQ from the
//! nbiq ring -> fine-tune mixer -> [`Demod`] (plutosat-dsp) -> 12 kHz int16
//! audio in fixed blocks, and the signal meter.
//!
//! * Fine tuning: a phase-continuous NCO here (not the demodulator's
//!   `tune_hz`, which rebuilds the filters on every change) moves the
//!   wanted signal from `tune_hz` in the channel to 0, so dragging the VFO
//!   gives no clicks. A retune of the nbiq NCO is applied at the sample
//!   where the core switched (the write pointer read right after the FINC
//!   write), so the two changes cancel.
//! * Meter (every `meter_every` audio samples): the passband level from
//!   the audio before the AGC (`audio power / AGC gain^2`, x2 for the real
//!   part of a complex signal), its peak, the whole channel's power, the
//!   AGC gain. dBFS: 0 = a full-scale ADC tone (amplitude 16384 in the
//!   samples at the core's gain 8), as in the spectra.

use plutosat_dsp::nbdemod::{Demod, DemodConfig, FS_IN, FS_OUT};

/// 20 log10(32768 / 16384): int16 full scale -> ADC full scale.
pub const DB_ADC: f32 = 6.0206;
/// Input samples per audio sample.
pub const DECIM: u64 = (FS_IN / FS_OUT) as u64;

/// Phase-continuous mixer by exp(-j 2 pi f n / fs).
#[derive(Debug, Clone)]
pub struct TuneNco {
    ph: [f64; 2],
    step: [f64; 2],
    pub freq: f64,
    n: u32,
}

impl TuneNco {
    pub fn new(freq: f64) -> TuneNco {
        let mut t = TuneNco { ph: [1.0, 0.0], step: [1.0, 0.0], freq: 0.0, n: 0 };
        t.set(freq);
        t
    }

    pub fn set(&mut self, freq: f64) {
        let w = -2.0 * std::f64::consts::PI * freq / FS_IN;
        self.step = [w.cos(), w.sin()];
        self.freq = freq;
    }

    pub fn mix(&mut self, x: &mut [[f32; 2]]) {
        if self.freq == 0.0 {
            return;
        }
        let (mut p, s) = (self.ph, self.step);
        for v in x.iter_mut() {
            let (c, d) = (p[0] as f32, p[1] as f32);
            *v = [v[0] * c - v[1] * d, v[0] * d + v[1] * c];
            p = [p[0] * s[0] - p[1] * s[1], p[0] * s[1] + p[1] * s[0]];
        }
        self.n += x.len() as u32;
        if self.n >= 4096 {
            self.n = 0;
            let g = 1.0 / (p[0] * p[0] + p[1] * p[1]).sqrt();
            p = [p[0] * g, p[1] * g];
        }
        self.ph = p;
    }
}

/// One meter reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meter {
    /// Audio sample counter at the end of the interval.
    pub counter: u64,
    /// RMS level in the passband, dBFS.
    pub level_dbfs: f32,
    /// Peak in the passband, dBFS.
    pub peak_dbfs: f32,
    /// Power of the whole 48 kHz channel, dBFS.
    pub channel_dbfs: f32,
    pub agc_gain_db: f32,
}

/// What [`ChannelDsp::process`] produces.
#[derive(Debug)]
pub enum Out<'a> {
    /// A block of audio: the counter of its first sample (12 kHz samples
    /// since the session started, lost ones included), the samples, and
    /// whether audio before it is missing (start, ring overrun).
    Audio {
        counter: u64,
        samples: &'a [i16],
        gap: bool,
    },
    Meter(Meter),
}

fn db(p: f64) -> f32 {
    if p > 1e-30 {
        (10.0 * p.log10()) as f32
    } else {
        -300.0
    }
}

pub struct ChannelDsp {
    demod: Demod,
    nco: TuneNco,
    /// Pending NCO change at an input sample index.
    pending: Option<(u64, f64)>,
    /// Input samples consumed (channel sample index).
    pos: u64,
    audio: Vec<i16>,
    /// Counter of audio[0].
    a_start: u64,
    block: usize,
    gap: bool,
    meter_every: usize,
    m_n: usize,
    m_sum: f64,
    m_peak: f32,
    c_sum: f64,
    c_n: u64,
    x: Vec<[f32; 2]>,
}

impl ChannelDsp {
    /// `block`: audio samples per message; `meter_every`: audio samples
    /// per meter reading; `tune_hz`: the wanted signal's offset in the
    /// channel.
    pub fn new(cfg: DemodConfig, tune_hz: f64, block: usize, meter_every: usize) -> Result<ChannelDsp, String> {
        Ok(ChannelDsp {
            demod: Demod::new(DemodConfig { tune_hz: 0.0, ..cfg }).map_err(|e| e.0)?,
            nco: TuneNco::new(tune_hz),
            pending: None,
            pos: 0,
            audio: Vec::with_capacity(2 * block),
            a_start: 0,
            block: block.max(1),
            gap: true,
            meter_every: meter_every.max(1),
            m_n: 0,
            m_sum: 0.0,
            m_peak: 0.0,
            c_sum: 0.0,
            c_n: 0,
            x: Vec::new(),
        })
    }

    pub fn tune_hz(&self) -> f64 {
        self.pending.map(|p| p.1).unwrap_or(self.nco.freq)
    }

    /// Change the fine tuning now (the VFO moved within the channel).
    pub fn set_tune(&mut self, hz: f64) {
        self.pending = None;
        self.nco.set(hz);
    }

    /// Change the fine tuning now, or, while a change at a later sample is
    /// pending (the nbiq NCO moves there), change what it changes to.
    pub fn retune(&mut self, hz: f64) {
        match self.pending.as_mut() {
            Some(p) => p.1 = hz,
            None => self.nco.set(hz),
        }
    }

    /// Change the fine tuning at input sample `at` (the nbiq NCO moved there).
    pub fn set_tune_at(&mut self, at: u64, hz: f64) {
        if at <= self.pos {
            self.set_tune(hz);
        } else {
            self.pending = Some((at, hz));
        }
    }

    /// Mode / filter / AGC change.
    pub fn set_config(&mut self, cfg: DemodConfig) -> Result<(), String> {
        self.demod.set_config(DemodConfig { tune_hz: 0.0, ..cfg }).map_err(|e| e.0)
    }

    /// Input samples consumed so far.
    pub fn pos(&self) -> u64 {
        self.pos
    }

    /// Audio delay of the filters and the AGC look-ahead, ms.
    pub fn delay_ms(&self) -> f64 {
        self.demod.cost().delay_ms
    }

    /// `lost` input samples were lost (ring overrun): the audio counter
    /// skips them and the next block is flagged.
    pub fn skip(&mut self, lost: u64, sink: &mut dyn FnMut(Out)) {
        if !self.audio.is_empty() {
            sink(Out::Audio { counter: self.a_start, samples: &self.audio, gap: self.gap });
            self.gap = false;
            self.a_start += self.audio.len() as u64;
            self.audio.clear();
        }
        self.pos += lost;
        self.a_start += lost / DECIM;
        self.gap = true;
    }

    /// Process interleaved int16 I, Q.
    pub fn process(&mut self, iq: &[i16], sink: &mut dyn FnMut(Out)) {
        let n = (iq.len() / 2) as u64;
        if let Some((at, hz)) = self.pending {
            if at < self.pos + n {
                let k = (at.saturating_sub(self.pos) as usize) * 2;
                self.run(&iq[..k], sink);
                self.nco.set(hz);
                self.pending = None;
                self.run(&iq[k..], sink);
                return;
            }
        }
        self.run(iq, sink);
    }

    fn run(&mut self, iq: &[i16], sink: &mut dyn FnMut(Out)) {
        const S: f32 = 1.0 / 32768.0;
        let mut x = std::mem::take(&mut self.x);
        x.clear();
        let mut cs = 0.0f64;
        x.extend(iq.chunks_exact(2).map(|c| {
            let (i, q) = (c[0] as f32, c[1] as f32);
            cs += (i * i + q * q) as f64;
            [i * S, q * S]
        }));
        self.pos += x.len() as u64;
        self.c_sum += cs;
        self.c_n += x.len() as u64;
        self.nco.mix(&mut x);
        let mut produced: Vec<f32> = Vec::with_capacity(x.len() / 4 + 8);
        self.demod.process_f32(&x, |v| produced.push(v));
        self.x = x;
        for v in produced {
            self.m_sum += (v * v) as f64;
            self.m_peak = self.m_peak.max(v.abs());
            self.m_n += 1;
            let s = (v * 32767.0).clamp(-32767.0, 32767.0);
            self.audio.push(if s >= 0.0 { s + 0.5 } else { s - 0.5 } as i16);
            if self.audio.len() == self.block {
                sink(Out::Audio { counter: self.a_start, samples: &self.audio, gap: self.gap });
                self.gap = false;
                self.a_start += self.block as u64;
                self.audio.clear();
            }
            if self.m_n == self.meter_every {
                let g = self.demod.agc_gain_db();
                let rms = db(2.0 * self.m_sum / self.m_n as f64) - g + DB_ADC;
                let peak = db((self.m_peak as f64).powi(2)) - g + DB_ADC;
                let ch = db(self.c_sum / self.c_n.max(1) as f64 / (32768.0 * 32768.0)) + DB_ADC;
                sink(Out::Meter(Meter {
                    counter: self.a_start + self.audio.len() as u64,
                    level_dbfs: rms.max(-200.0),
                    peak_dbfs: peak.max(-200.0),
                    channel_dbfs: ch.max(-200.0),
                    agc_gain_db: g,
                }));
                self.m_n = 0;
                self.m_sum = 0.0;
                self.m_peak = 0.0;
                self.c_sum = 0.0;
                self.c_n = 0;
            }
        }
    }
}

/// Frequency of the strongest component of `audio` (12 kHz) between `lo`
/// and `hi` Hz, by a DFT scan in 1 Hz steps (tests and the board check).
pub fn peak_freq(audio: &[i16], fs: f64, lo: f64, hi: f64) -> (f64, f64) {
    let mut best = (0.0, -1.0);
    let mut f = lo;
    while f <= hi {
        let w = 2.0 * std::f64::consts::PI * f / fs;
        let (mut re, mut im) = (0.0, 0.0);
        for (n, &s) in audio.iter().enumerate() {
            let p = w * n as f64;
            re += s as f64 * p.cos();
            im += s as f64 * p.sin();
        }
        let m = re * re + im * im;
        if m > best.1 {
            best = (f, m);
        }
        f += 1.0;
    }
    (best.0, best.1.sqrt() * 2.0 / audio.len() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nb::band::{Band, Generator};
    use crate::nb::session::SessionCfg;

    /// Run 2 s of a channel through a session; returns the audio after the
    /// first 0.5 s and the last meter reading.
    fn run(band: &Band, centre: f64, cfg: &SessionCfg, tune: f64) -> (Vec<i16>, Meter, Vec<(u64, usize, bool)>) {
        let mut g = Generator::new(band, centre, 48e3, 0.0);
        let mut d = ChannelDsp::new(cfg.demod_config(), tune, 360, 1200).unwrap();
        let (mut audio, mut meter, mut blocks) = (Vec::new(), None, Vec::new());
        let mut iq = Vec::new();
        for _ in 0..200 {
            iq.clear();
            g.generate(480, &mut iq);
            d.process(&iq, &mut |o| match o {
                Out::Audio { counter, samples, gap } => {
                    blocks.push((counter, samples.len(), gap));
                    audio.extend_from_slice(samples);
                }
                Out::Meter(m) => meter = Some(m),
            });
        }
        (audio[6000..].to_vec(), meter.unwrap(), blocks)
    }

    #[test]
    fn usb_tone_comes_out_at_the_offset() {
        // carrier 12.345 kHz above the channel centre, VFO 1 kHz below it
        let centre = 739.7e6;
        let band = Band::tone(centre + 12345.0, -40.0);
        let cfg = SessionCfg { freq_hz: centre + 11345.0, ..Default::default() };
        let (a, m, blocks) = run(&band, centre, &cfg, cfg.freq_hz - centre);
        let (f, amp) = peak_freq(&a, 12e3, 200.0, 3000.0);
        assert!((f - 1000.0).abs() <= 1.0, "{f}");
        assert!(amp > 3000.0, "AGC brings it up: {amp}");
        assert!((m.level_dbfs + 40.0).abs() < 1.0, "meter {m:?}");
        assert!((m.peak_dbfs + 40.0).abs() < 1.5, "meter {m:?}");
        assert!((m.channel_dbfs + 40.0).abs() < 0.2, "meter {m:?}");
        // fixed blocks, consecutive counters, the first one flagged
        assert!(blocks.iter().all(|b| b.1 == 360));
        assert!(blocks[0].2 && blocks[1..].iter().all(|b| !b.2));
        assert!(blocks.windows(2).all(|w| w[1].0 == w[0].0 + 360));
        assert_eq!(blocks.len(), 200 * 120 / 360);
    }

    #[test]
    fn lsb_and_cw() {
        let centre = 739.7e6;
        let band = Band::tone(centre - 5000.0, -60.0);
        let lsb = SessionCfg { freq_hz: centre - 3500.0, mode: "lsb".into(), ..Default::default() };
        let (a, m, _) = run(&band, centre, &lsb, -3500.0);
        assert!((peak_freq(&a, 12e3, 200.0, 3000.0).0 - 1500.0).abs() <= 1.0);
        assert!((m.level_dbfs + 60.0).abs() < 1.0, "{m:?}");
        let cw = SessionCfg { freq_hz: centre - 5000.0, mode: "cw".into(), filter_hz: 200.0, ..Default::default() };
        let (a, _, _) = run(&band, centre, &cw, -5000.0);
        assert!((peak_freq(&a, 12e3, 200.0, 3000.0).0 - 700.0).abs() <= 1.0);
        // the other sideband is rejected: USB at the LSB dial gives nothing
        let strong = Band::tone(centre - 5000.0, -20.0);
        let usb = SessionCfg { mode: "usb".into(), agc: "off".into(), manual_gain_db: 10.0, ..lsb.clone() };
        let (a, _, _) = run(&strong, centre, &usb, -3500.0);
        let lsb_off = SessionCfg { agc: "off".into(), manual_gain_db: 10.0, ..lsb };
        let (b, _, _) = run(&strong, centre, &lsb_off, -3500.0);
        let (pa, pb) = (peak_freq(&a, 12e3, 200.0, 3000.0).1, peak_freq(&b, 12e3, 200.0, 3000.0).1);
        assert!(20.0 * (pb / pa.max(1e-9)).log10() > 60.0, "opposite sideband {pa} vs {pb}");
    }

    #[test]
    fn retune_at_a_sample_is_continuous() {
        let mut d = ChannelDsp::new(SessionCfg::default().demod_config(), 1000.0, 360, 1200).unwrap();
        d.set_tune_at(700, 2000.0);
        assert_eq!(d.tune_hz(), 2000.0);
        let iq = vec![0i16; 960];
        d.process(&iq, &mut |_| {});
        assert_eq!(d.nco.freq, 1000.0);
        d.process(&iq, &mut |_| {});
        assert_eq!(d.nco.freq, 2000.0);
        assert_eq!(d.pos(), 960);
        let mut got = vec![];
        d.skip(4800, &mut |o| {
            if let Out::Audio { counter, samples, .. } = o {
                got.push((counter, samples.len()));
            }
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 0);
        assert!((230..=250).contains(&got[0].1), "{got:?}");
        assert_eq!(d.a_start, got[0].1 as u64 + 1200);
        assert!(d.gap);
    }
}
