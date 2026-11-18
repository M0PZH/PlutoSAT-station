//! The RADE V1 receiver split for plutosatd's recorder (`csrc/rade_rec.c`):
//!
//! - [`FrontEnd`]: acquisition, sync and OFDM demodulation of 8 kHz modem
//!   audio into latent frames (3 x 80 floats per 120 ms), no neural network;
//! - [`Decoder`]: the RADE decoder network (latents -> LPCNet features) and
//!   the FARGAN vocoder (features -> 16 kHz speech);
//! - [`encode_iq`]: speech -> RADE modem signal (tests, the simulator);
//! - [`DirectRx`]: rade_c's whole receiver as the browser runs it
//!   (`csrc/rade_wasm.c`), the reference for tests.

use std::os::raw::{c_int, c_longlong};

/// Latent floats per modem frame.
pub const NZ: usize = 240;
/// End-of-over soft bits.
pub const NEOO: usize = 180;
/// Feature floats per modem frame (12 frames of 36).
pub const NFEAT: usize = 432;
/// Floats per feature frame.
pub const FEAT_FRAME: usize = 36;
/// Modem frame, samples at 8 kHz (120 ms).
pub const NMF: usize = 960;
/// Modem sample rate.
pub const FS: u32 = 8000;
/// Speech sample rate of the decoder.
pub const SPEECH_FS: u32 = 16000;
/// Speech samples per feature frame (10 ms at 16 kHz).
pub const SPEECH_FRAME: usize = 160;

#[repr(C)]
struct RawFrame {
    flags: c_int,
    state: c_int,
    pilots_ok: c_int,
    snr_db: f32,
    freq_hz: f32,
    pos: c_longlong,
    z: [f32; NZ],
    eoo: [f32; NEOO],
}

#[repr(C)]
struct Fe {
    _p: [u8; 0],
}
#[repr(C)]
struct Dec {
    _p: [u8; 0],
}
#[repr(C)]
struct Wrx {
    _p: [u8; 0],
}

#[cfg(rade_c)]
mod ffi {
    use super::{c_int, c_longlong, Dec, Fe, RawFrame, Wrx};
    extern "C" {
        pub(super) fn raderec_fe_new() -> *mut Fe;
        pub(super) fn raderec_fe_free(f: *mut Fe);
        pub(super) fn raderec_fe_reset(f: *mut Fe);
        pub(super) fn raderec_fe_nin(f: *mut Fe) -> c_int;
        pub(super) fn raderec_fe_process(f: *mut Fe, iq: *const f32, out: *mut RawFrame) -> c_int;
        pub(super) fn raderec_fe_backfill(f: *mut Fe, first: c_longlong, floor: c_longlong, max: c_int, z: *mut f32, pos: *mut c_longlong, snr: *mut f32) -> c_int;
        pub(super) fn raderec_dec_new() -> *mut Dec;
        pub(super) fn raderec_dec_free(d: *mut Dec);
        pub(super) fn raderec_dec_reset(d: *mut Dec);
        pub(super) fn raderec_dec_frame(d: *mut Dec, z: *const f32, features: *mut f32) -> c_int;
        pub(super) fn raderec_dec_synth(d: *mut Dec, features36: *const f32, pcm: *mut f32) -> c_int;
        pub(super) fn raderec_encode_iq(speech: *const f32, n: c_int, eoo_bits: *const f32, out: *mut f32, max: c_int, features: *mut f32, max_feat: c_int, nfeat: *mut c_int) -> c_int;
        pub(super) fn radew_rx_new(modem_rate: c_int, speech_rate: c_int) -> *mut Wrx;
        pub(super) fn radew_rx_free(x: *mut Wrx);
        pub(super) fn radew_rx_out(x: *mut Wrx) -> *mut f32;
        pub(super) fn radew_rx_push(x: *mut Wrx, modem: *const f32, n: c_int) -> c_int;
        pub(super) fn radew_rx_log_features(x: *mut Wrx, on: c_int);
        pub(super) fn radew_rx_logged(x: *mut Wrx) -> *mut f32;
        pub(super) fn radew_rx_n_logged(x: *mut Wrx) -> c_int;
        pub(super) fn radew_rx_eoo_count(x: *mut Wrx) -> c_int;
    }
}

#[cfg(not(rade_c))]
mod ffi {
    //! Built without the C code (no sources or no clang: build.rs): every
    //! call panics; check [`super::AVAILABLE`] first.
    #![allow(clippy::missing_safety_doc)]
    use super::{c_int, c_longlong, Dec, Fe, RawFrame, Wrx};

    fn unavailable() -> ! {
        panic!("plutosat-rade was built without the RADE C code (run fetch-sources.sh, have clang, rebuild)")
    }

    pub(super) unsafe fn raderec_fe_new() -> *mut Fe {
        unavailable()
    }

    pub(super) unsafe fn raderec_fe_free(_f: *mut Fe) {
        unavailable()
    }

    pub(super) unsafe fn raderec_fe_reset(_f: *mut Fe) {
        unavailable()
    }

    pub(super) unsafe fn raderec_fe_nin(_f: *mut Fe) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn raderec_fe_process(_f: *mut Fe, _iq: *const f32, _out: *mut RawFrame) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn raderec_fe_backfill(_f: *mut Fe, _first: c_longlong, _floor: c_longlong, _max: c_int, _z: *mut f32, _pos: *mut c_longlong, _snr: *mut f32) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn raderec_dec_new() -> *mut Dec {
        unavailable()
    }

    pub(super) unsafe fn raderec_dec_free(_d: *mut Dec) {
        unavailable()
    }

    pub(super) unsafe fn raderec_dec_reset(_d: *mut Dec) {
        unavailable()
    }

    pub(super) unsafe fn raderec_dec_frame(_d: *mut Dec, _z: *const f32, _features: *mut f32) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn raderec_dec_synth(_d: *mut Dec, _features36: *const f32, _pcm: *mut f32) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn raderec_encode_iq(_speech: *const f32, _n: c_int, _eoo_bits: *const f32, _out: *mut f32, _max: c_int, _features: *mut f32, _max_feat: c_int, _nfeat: *mut c_int) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_new(_modem_rate: c_int, _speech_rate: c_int) -> *mut Wrx {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_free(_x: *mut Wrx) {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_out(_x: *mut Wrx) -> *mut f32 {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_push(_x: *mut Wrx, _modem: *const f32, _n: c_int) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_log_features(_x: *mut Wrx, _on: c_int) {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_logged(_x: *mut Wrx) -> *mut f32 {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_n_logged(_x: *mut Wrx) -> c_int {
        unavailable()
    }

    pub(super) unsafe fn radew_rx_eoo_count(_x: *mut Wrx) -> c_int {
        unavailable()
    }
}

use ffi::*;

/// The C code is built in (else every constructor panics).
pub const AVAILABLE: bool = cfg!(rade_c);

/// Tests that need the C code: true when it is built; otherwise skip (a
/// message on stderr), or panic when PLUTOSAT_RADE_REQUIRED=1.
pub fn test_available(test: &str) -> bool {
    if AVAILABLE {
        return true;
    }
    if std::env::var("PLUTOSAT_RADE_REQUIRED").is_ok_and(|v| v == "1") {
        panic!("{test}: plutosat-rade is built without RADE and PLUTOSAT_RADE_REQUIRED=1");
    }
    eprintln!("{test}: skipped: plutosat-rade is built without RADE (crates/plutosat-rade/fetch-sources.sh, clang)");
    false
}

/// Receiver state after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Search,
    Candidate,
    Sync,
}

/// One front-end step that produced something: a latent frame or an EOO.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Input sample index (8 kHz, since the front end started) of the
    /// frame's pilot symbol.
    pub pos: i64,
    /// The frame's pilots passed the check (else the receiver is holding
    /// sync through a fade or the end of a signal).
    pub pilots_ok: bool,
    /// Smoothed SNR estimate in 3 kHz, dB.
    pub snr_db: f32,
    /// Frequency offset estimate, Hz.
    pub freq_hz: f32,
    /// The latents (NZ floats); empty for an EOO.
    pub z: Vec<f32>,
    /// The end-of-over soft bits (NEOO), if this is the EOO frame.
    pub eoo: Option<Vec<f32>>,
}

/// What one step reported.
#[derive(Debug, Clone, Default)]
pub struct Step {
    /// The receiver went into sync (the next frames are an over's first).
    pub synced: bool,
    /// The receiver lost sync (3 s without valid pilots), not at an EOO.
    pub lost: bool,
    pub frame: Option<Frame>,
    pub state_sync: bool,
    pub snr_db: f32,
    pub freq_hz: f32,
}

/// The modem front end (no neural network): about 1 MB of state.
pub struct FrontEnd {
    p: *mut Fe,
    pending: Vec<f32>,
    raw: Box<RawFrame>,
    total: i64,
    state: State,
}

// SAFETY: the C state is owned and only used through &mut self
unsafe impl Send for FrontEnd {}

impl Default for FrontEnd {
    fn default() -> Self {
        Self::new()
    }
}

impl FrontEnd {
    pub fn new() -> FrontEnd {
        // SAFETY: plain constructor; null is checked
        let p = unsafe { raderec_fe_new() };
        assert!(!p.is_null(), "raderec_fe_new: out of memory");
        let raw = Box::new(RawFrame { flags: 0, state: 0, pilots_ok: 0, snr_db: 0.0, freq_hz: 0.0, pos: 0, z: [0.0; NZ], eoo: [0.0; NEOO] });
        FrontEnd { p, pending: Vec::with_capacity(2 * (NMF + 160)), raw, total: 0, state: State::Search }
    }

    pub fn reset(&mut self) {
        // SAFETY: valid state
        unsafe { raderec_fe_reset(self.p) };
        self.pending.clear();
        self.total = 0;
        self.state = State::Search;
    }

    /// Samples pushed so far.
    pub fn total(&self) -> i64 {
        self.total
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Real modem audio at 8 kHz (float, int16 / 32768 scale): rade_rx's
    /// real-input scaling (x 2 / RADE_INT16_SCALE on int16).
    pub fn push_real(&mut self, x: &[f32], out: &mut Vec<Step>) {
        for &v in x {
            self.pending.extend([v * 4.0, 0.0]);
            self.total += 1;
            self.step_if_ready(out);
        }
    }

    /// The analytic signal of the modem audio (its real part is the audio,
    /// same scale as [`FrontEnd::push_real`]): a frequency-shifted input.
    pub fn push_analytic(&mut self, x: &[[f32; 2]], out: &mut Vec<Step>) {
        for v in x {
            self.pending.extend([v[0] * 2.0, v[1] * 2.0]);
            self.total += 1;
            self.step_if_ready(out);
        }
    }

    fn step_if_ready(&mut self, out: &mut Vec<Step>) {
        // SAFETY: valid state
        let nin = unsafe { raderec_fe_nin(self.p) } as usize;
        if self.pending.len() < 2 * nin {
            return;
        }
        // SAFETY: pending holds nin complex samples; raw is a whole frame
        let flags = unsafe { raderec_fe_process(self.p, self.pending.as_ptr(), &mut *self.raw) };
        self.pending.clear();
        let r = &self.raw;
        self.state = match r.state {
            0 => State::Search,
            1 => State::Candidate,
            _ => State::Sync,
        };
        let frame = (flags & 3 != 0).then(|| Frame {
            pos: r.pos,
            pilots_ok: r.pilots_ok != 0,
            snr_db: r.snr_db,
            freq_hz: r.freq_hz,
            z: if flags & 1 != 0 { r.z.to_vec() } else { Vec::new() },
            eoo: (flags & 2 != 0).then(|| r.eoo.to_vec()),
        });
        out.push(Step {
            synced: flags & 4 != 0,
            lost: flags & 8 != 0,
            frame,
            state_sync: self.state == State::Sync,
            snr_db: r.snr_db,
            freq_hz: r.freq_hz,
        });
    }

    /// Re-demodulates up to `max` frames before the frame at `first_pos`
    /// (back while their pilots pass, not before `floor_pos`, within the
    /// last 3 s of input) with the current timing and frequency: the start
    /// of an over that went by while the receiver acquired. Time order.
    pub fn backfill(&mut self, first_pos: i64, floor_pos: i64, max: usize) -> Vec<Frame> {
        if max == 0 {
            return Vec::new();
        }
        let mut z = vec![0f32; max * NZ];
        let mut pos = vec![0 as c_longlong; max];
        let mut snr = vec![0f32; max];
        // SAFETY: buffers sized for max frames
        let n = unsafe { raderec_fe_backfill(self.p, first_pos, floor_pos, max as c_int, z.as_mut_ptr(), pos.as_mut_ptr(), snr.as_mut_ptr()) } as usize;
        let freq = self.raw.freq_hz;
        (0..n)
            .map(|i| Frame { pos: pos[i], pilots_ok: true, snr_db: snr[i], freq_hz: freq, z: z[i * NZ..(i + 1) * NZ].to_vec(), eoo: None })
            .collect()
    }
}

impl Drop for FrontEnd {
    fn drop(&mut self) {
        // SAFETY: owned
        unsafe { raderec_fe_free(self.p) };
    }
}

/// The RADE decoder network and FARGAN: latents -> features -> speech.
pub struct Decoder {
    p: *mut Dec,
}

// SAFETY: owned C state used through &mut self
unsafe impl Send for Decoder {}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Decoder {
        // SAFETY: plain constructor
        let p = unsafe { raderec_dec_new() };
        assert!(!p.is_null(), "raderec_dec_new failed");
        Decoder { p }
    }

    /// A new over (or a new sync within one): the networks start again.
    pub fn reset(&mut self) {
        // SAFETY: valid state
        unsafe { raderec_dec_reset(self.p) };
    }

    /// One modem frame's latents (NZ) -> NFEAT feature floats; returns the
    /// unique-word errors among its 3 aux symbols.
    pub fn frame(&mut self, z: &[f32], features: &mut [f32]) -> u32 {
        assert!(z.len() >= NZ && features.len() >= NFEAT);
        // SAFETY: sizes checked
        unsafe { raderec_dec_frame(self.p, z.as_ptr(), features.as_mut_ptr()) as u32 }
    }

    /// One feature frame (36) -> 160 samples at 16 kHz into `pcm`; false
    /// during the warm-up (the first 5 frames of an over).
    pub fn synth(&mut self, features36: &[f32], pcm: &mut [f32]) -> bool {
        assert!(features36.len() >= FEAT_FRAME && pcm.len() >= SPEECH_FRAME);
        // SAFETY: sizes checked
        unsafe { raderec_dec_synth(self.p, features36.as_ptr(), pcm.as_mut_ptr()) != 0 }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: owned
        unsafe { raderec_dec_free(self.p) };
    }
}

/// 16 kHz speech (float +-1) -> RADE V1 modem signal, 8 kHz complex (the
/// analytic signal; the real modem audio is its real part, peaks near
/// 0.3), the last frame zero-padded, then the EOO frame (`eoo_bits`: NEOO
/// soft bits). Also returns the encoded features (36 floats per 10 ms).
pub fn encode_iq(speech: &[f32], eoo_bits: Option<&[f32]>) -> (Vec<[f32; 2]>, Vec<f32>) {
    let frames = speech.len() / SPEECH_FRAME;
    let mframes = frames.div_ceil(12) + 1;
    let max = mframes * NMF + 2 * NMF;
    let mut out = vec![0f32; 2 * max];
    let mut feat = vec![0f32; mframes * NFEAT];
    let mut nf: c_int = 0;
    if let Some(b) = eoo_bits {
        assert!(b.len() >= NEOO);
    }
    // SAFETY: buffers sized above
    let n = unsafe {
        raderec_encode_iq(
            speech.as_ptr(),
            speech.len() as c_int,
            eoo_bits.map_or(std::ptr::null(), |b| b.as_ptr()),
            out.as_mut_ptr(),
            max as c_int,
            feat.as_mut_ptr(),
            feat.len() as c_int,
            &mut nf,
        )
    };
    assert!(n >= 0, "raderec_encode_iq failed");
    feat.truncate(nf as usize);
    (out[..2 * n as usize].chunks_exact(2).map(|c| [c[0], c[1]]).collect(), feat)
}

/// rade_c's complete receiver as the browser runs it (`rade_wasm.c`): real
/// modem audio in, speech out. Tests: the reference for the recorder.
pub struct DirectRx {
    p: *mut Wrx,
}

// SAFETY: owned C state
unsafe impl Send for DirectRx {}

impl DirectRx {
    pub fn new(modem_rate: u32, speech_rate: u32) -> DirectRx {
        // SAFETY: constructor
        let p = unsafe { radew_rx_new(modem_rate as c_int, speech_rate as c_int) };
        assert!(!p.is_null(), "radew_rx_new failed");
        // SAFETY: valid
        unsafe { radew_rx_log_features(p, 1) };
        DirectRx { p }
    }

    /// Modem audio (float +-1) -> speech.
    pub fn push(&mut self, x: &[f32]) -> Vec<f32> {
        // SAFETY: the output is valid for n samples until the next call
        unsafe {
            let n = radew_rx_push(self.p, x.as_ptr(), x.len() as c_int);
            assert!(n >= 0);
            std::slice::from_raw_parts(radew_rx_out(self.p), n as usize).to_vec()
        }
    }

    /// Every feature frame decoded so far (36 floats each).
    pub fn features(&self) -> Vec<f32> {
        // SAFETY: logged buffer of n floats
        unsafe {
            let n = radew_rx_n_logged(self.p) as usize;
            if n == 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(radew_rx_logged(self.p), n).to_vec()
        }
    }

    pub fn eoo_count(&self) -> u32 {
        // SAFETY: valid
        unsafe { radew_rx_eoo_count(self.p) as u32 }
    }
}

impl Drop for DirectRx {
    fn drop(&mut self) {
        // SAFETY: owned
        unsafe { radew_rx_free(self.p) };
    }
}

/// radae's `loss.py` feature distortion between sent and decoded features
/// (36 floats per frame, the first 20 used), time-aligned by the best
/// offset (the same as `js/rade.js` featureLoss). Returns (loss, the
/// decoded stream's offset in seconds).
pub fn feature_loss(sent: &[f32], decoded: &[f32]) -> (f64, f64) {
    let nf = FEAT_FRAME;
    let pad = 100usize;
    let ntx = sent.len() / nf;
    let nrx = decoded.len() / nf;
    let n = ntx + 2 * pad;
    if nrx == 0 || nrx >= n {
        return (f64::NAN, f64::NAN);
    }
    let mut y = vec![0f32; n * nf];
    y[pad * nf..(pad + ntx) * nf].copy_from_slice(&sent[..ntx * nf]);
    let frame = |a: usize, b: usize| -> f64 {
        let mut s = 0.0f64;
        for i in 0..18 {
            s += ((decoded[b + i] - y[a + i]) as f64).powi(2);
        }
        let w = ((y[a + 19] + 0.5).max(0.0) as f64).powi(2);
        s += 3.0 * (10.0 / 18.0) * (2.0 * (decoded[b + 18] - y[a + 18]) as f64).abs() * w + (1.0 / 18.0) * ((decoded[b + 19] - y[a + 19]) as f64).powi(2);
        s / 20.0
    };
    let (mut best, mut best_st) = (f64::INFINITY, 0usize);
    for st in 0..n - nrx {
        let mut s = 0.0;
        for f in 0..nrx {
            s += frame((st + f) * nf, f * nf);
        }
        s /= nrx as f64;
        if s < best {
            best = s;
            best_st = st;
        }
    }
    (best, (best_st as f64 - pad as f64) * 0.01)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech() -> Vec<f32> {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/third_party/rade_c/wav/brian_g8sez.wav");
        let b = std::fs::read(p).expect("run fetch-sources.sh");
        // 16 kHz mono int16 with a 44-byte header (checked)
        assert_eq!(&b[..4], b"RIFF");
        b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect()
    }

    /// Front end + decoder = rade_c's receiver: the same features as the
    /// direct decode of the same modem audio.
    #[test]
    fn split_receiver_matches_direct_decode() {
        if !test_available("split_receiver_matches_direct_decode") {
            return;
        }
        let s = speech();
        let (iq, sent) = encode_iq(&s, None);
        let mut audio: Vec<f32> = vec![0.0; 8000];
        audio.extend(iq.iter().map(|v| v[0] * 0.5));
        audio.extend(vec![0.0; 8000]);

        let mut direct = DirectRx::new(FS, SPEECH_FS);
        direct.push(&audio);
        let fd = direct.features();
        assert_eq!(direct.eoo_count(), 1);

        let mut fe = FrontEnd::new();
        let mut steps = Vec::new();
        fe.push_real(&audio, &mut steps);
        let frames: Vec<&Frame> = steps.iter().filter_map(|s| s.frame.as_ref()).collect();
        assert!(steps.iter().filter(|s| s.synced).count() == 1);
        assert!(frames.last().unwrap().eoo.is_some());
        let mut dec = Decoder::new();
        let mut feats = Vec::new();
        let mut f = vec![0f32; NFEAT];
        let mut uw = 0;
        for fr in frames.iter().filter(|f| f.eoo.is_none()) {
            uw += dec.frame(&fr.z, &mut f);
            feats.extend_from_slice(&f);
        }
        assert_eq!(uw, 0);
        assert_eq!(feats.len(), fd.len());
        let maxdiff = feats.iter().zip(&fd).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(maxdiff < 1e-4, "max feature difference {maxdiff}");
        let (loss, _) = feature_loss(&sent, &feats);
        assert!(loss < 0.15, "loss {loss}");
    }

    /// The beacon lock retunes every narrowband channel slowly (at most
    /// slew_hz_s, 0.5 Hz/s by default, on top of the LNB's drift): the
    /// receiver follows a frequency ramp of up to 1 Hz/s without losing
    /// sync or speech.
    #[test]
    fn follows_a_frequency_ramp() {
        if !test_available("follows_a_frequency_ramp") {
            return;
        }
        let s = speech();
        let (iq, sent) = encode_iq(&s, None);
        // (at 1.5 Hz/s the frequency tracking falls behind and the speech is lost)
        for rate in [0.5f64, 1.0] {
            let f0 = -10.0;
            let mut x: Vec<[f32; 2]> = vec![[0.0, 0.0]; 8000];
            for (n, v) in iq.iter().enumerate() {
                let t = n as f64 / 8000.0;
                let ph = 2.0 * std::f64::consts::PI * (f0 * t + rate * t * t / 2.0);
                let (sn, cs) = ph.sin_cos();
                let (re, im) = (v[0] as f64 * 0.5, v[1] as f64 * 0.5);
                x.push([(re * cs - im * sn) as f32, (re * sn + im * cs) as f32]);
            }
            x.extend(vec![[0.0, 0.0]; 8000]);
            let mut fe = FrontEnd::new();
            let mut steps = Vec::new();
            fe.push_analytic(&x, &mut steps);
            let syncs = steps.iter().filter(|s| s.synced).count();
            let lost = steps.iter().filter(|s| s.lost).count();
            let frames: Vec<&Frame> = steps.iter().filter_map(|s| s.frame.as_ref()).filter(|f| f.eoo.is_none()).collect();
            let bad = frames.iter().filter(|f| !f.pilots_ok).count();
            let mut dec = Decoder::new();
            let mut feats = Vec::new();
            let mut f = vec![0f32; NFEAT];
            for fr in &frames {
                dec.frame(&fr.z, &mut f);
                feats.extend_from_slice(&f);
            }
            let (loss, _) = feature_loss(&sent, &feats);
            let last = frames.last().map_or(0.0, |f| f.freq_hz);
            assert!(syncs == 1 && lost == 0 && bad == 0, "{rate} Hz/s: {syncs} syncs, {lost} lost, {bad} frames with failed pilots");
            assert!(loss < 0.12, "{rate} Hz/s: loss {loss}");
            let want = f0 + rate * iq.len() as f64 / 8000.0;
            // the tracking lags (2.5 Hz at 1 Hz/s) but holds
            assert!((last as f64 - want).abs() < 3.0 * rate, "{rate} Hz/s: offset {last} at the end, {want} wanted");
        }
    }

    /// The EOO frame's soft bits, clean channel.
    #[test]
    fn eoo_bits_arrive() {
        if !test_available("eoo_bits_arrive") {
            return;
        }
        let s = speech();
        let bits: Vec<f32> = (0..NEOO).map(|k| if (k * 7) % 5 < 2 { 1.0 } else { -1.0 }).collect();
        let (iq, _) = encode_iq(&s[..16000 * 3], Some(&bits));
        let mut audio: Vec<f32> = vec![0.0; 8000];
        audio.extend(iq.iter().map(|v| v[0] * 0.5));
        audio.extend(vec![0.0; 8000]);
        let mut fe = FrontEnd::new();
        let mut steps = Vec::new();
        fe.push_real(&audio, &mut steps);
        let eoo = steps.iter().filter_map(|s| s.frame.as_ref()).find_map(|f| f.eoo.clone()).expect("no EOO");
        let ok = eoo.iter().zip(&bits).filter(|(a, b)| (**a > 0.0) == (**b > 0.0)).count();
        assert_eq!(ok, NEOO, "{eoo:?}");
    }
}
#[cfg(test)]
mod backfill_tests {
    use super::*;

    /// The frames that went by while the receiver acquired are
    /// re-demodulated back to the first one, whatever the lead-in (lead 2 s:
    /// the receiver slips its timing at the first frame), and no further.
    #[test]
    fn backfill_reaches_the_start_of_the_over() {
        if !test_available("backfill_reaches_the_start_of_the_over") {
            return;
        }
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/third_party/rade_c/wav/brian_g8sez.wav");
        let b = std::fs::read(p).unwrap();
        let s: Vec<f32> = b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        let (iq, _) = encode_iq(&s[..16000 * 3], None);
        for lead in [0.5f64, 1.0, 2.0, 4.0] {
            let start = (lead * 8000.0) as i64;
            let mut audio: Vec<f32> = vec![0.0; start as usize];
            let mut seed = 1u32;
            for v in audio.iter_mut() {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                *v = ((seed >> 8) as f32 / 16777216.0 - 0.5) * 0.05;
            }
            audio.extend(iq.iter().map(|v| v[0] * 0.5));
            let mut fe = FrontEnd::new();
            let (mut first, mut done) = (false, false);
            for c in audio.chunks(960) {
                let mut steps = Vec::new();
                fe.push_real(c, &mut steps);
                for st in steps {
                    first |= st.synced;
                    if let (Some(f), true, false) = (st.frame, first, done) {
                        let bf = fe.backfill(f.pos, 0, 24);
                        let p0 = bf.first().map_or(f.pos, |b| b.pos);
                        assert!((0..200).contains(&(p0 - start)), "lead {lead}: first frame at {p0}, over at {start}");
                        assert!(bf.len() >= 3, "lead {lead}: {} frames re-demodulated", bf.len());
                        done = true;
                    }
                }
            }
            assert!(done, "lead {lead}: no sync");
        }
    }
}
