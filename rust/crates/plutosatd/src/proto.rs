//! WebSocket binary message layout (api.md section 3.4): a common 24-byte
//! little-endian header, kind-specific extensions, then the payload.

pub const VERSION: u8 = 1;
/// Protocol minor version (api.md changelog): 1 = narrowband (kinds 5, 6),
/// media timeline epoch (video / audio header 56 bytes); 2 = DATV transmit
/// (`/api/tx`, `/ws/tx` with the uplink kinds 16 / 17, streams tx0.*);
/// 3 = FT8, PLS, FFT lengths; 4 = TX loopback / band / arm countdown,
/// TS PSI limits, effective FFT length in `nb.config`; 5 = RX false-lock
/// watchdog; 6 = two DATV receive slots (RX core 2.0), `rx_core`,
/// `rx.status` `llrq`; 9 = TX key-frame buffer modes, output power;
/// 10 = MODCOD auto header search (`scan.mode`,
/// `scan.last_decode`, `scan.sweep_after`); 11 = narrowband transmit
/// (`/ws/nbtx`, `/api/nbtx`, binary kind 18); 12 = the beacon lock
/// (`/api/beacon`, stream `beacon`); 13 = the background recorder
/// (`/api/recorder`, stream `recorder`); 14 = 8PSK and short FECFRAMEs;
/// 15 = nbiq 2.1: seven narrowband user channels (0..3, 5..7).
pub const PROTOCOL_MINOR: u32 = 15;

pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;
pub const KIND_CONSTELLATION: u8 = 3;
pub const KIND_SPECTRUM: u8 = 4;
pub const KIND_NB_AUDIO: u8 = 5;
pub const KIND_NB_METER: u8 = 6;

pub const FLAG_KEY: u8 = 1 << 0;
pub const FLAG_DISCONT: u8 = 1 << 1;
pub const FLAG_RAW_CONST: u8 = 1 << 2;

pub const COMMON_LEN: usize = 24;
/// Video / audio header (1.1: timeline epoch at 48; 1.0 clients read H and
/// skip it).
pub const VIDEO_HDR: usize = 56;
pub const AUDIO_HDR: usize = 56;
pub const CONST_HDR: usize = 24;
pub const SPECTRUM_HDR: usize = 56;
pub const NB_AUDIO_HDR: usize = 48;
pub const NB_METER_HDR: usize = 48;

/// NB audio sample format: int16 little-endian, mono.
pub const FMT_S16_MONO: u16 = 1;

pub const FMT_I16_PAIRS: u16 = 1;
pub const FMT_F32_DB: u16 = 1;
pub const FMT_U8_DB: u16 = 2;

/// u8 spectrum scale: dB = U8_OFFSET + v * U8_STEP.
pub const U8_OFFSET: f32 = -140.0;
pub const U8_STEP: f32 = 0.5;

/// The fields of the common header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    pub source: u8,
    pub flags: u8,
    pub hdr_len: u16,
    pub codec: u16,
    pub seq: u32,
    pub extra: u32,
    pub ts: i64,
}

impl Header {
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(VERSION);
        out.push(self.kind);
        out.push(self.source);
        out.push(self.flags);
        out.extend_from_slice(&self.hdr_len.to_le_bytes());
        out.extend_from_slice(&self.codec.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.extra.to_le_bytes());
        out.extend_from_slice(&self.ts.to_le_bytes());
    }

    pub fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < COMMON_LEN || b[0] != VERSION {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Some(Header {
            kind: b[1],
            source: b[2],
            flags: b[3],
            hdr_len: u16_at(4),
            codec: u16_at(6),
            seq: u32_at(8),
            extra: u32_at(12),
            ts: i64::from_le_bytes(b[16..24].try_into().unwrap()),
        })
    }
}

/// Set flag bits in an encoded message (a copy).
pub fn with_flags(msg: &[u8], flags: u8) -> Vec<u8> {
    let mut v = msg.to_vec();
    if v.len() > 3 {
        v[3] |= flags;
    }
    v
}

fn opt(t: Option<u64>) -> i64 {
    t.map(|p| p as i64).unwrap_or(-1)
}

/// Monotonic clock (CLOCK_MONOTONIC) in microseconds: the receive time
/// stamps of the media messages.
#[allow(clippy::unnecessary_cast)] // time_t is 32 bits on armv7
pub fn mono_us() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid timespec
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as i64 * 1_000_000 + t.tv_nsec as i64 / 1000
}

/// Video access unit message; `pcr`: the last PCR before it, 90 kHz;
/// `recv_us`: [`mono_us`] when the DMA packet completing it was read.
#[allow(clippy::too_many_arguments)]
pub fn video(slot: u8, codec: u16, seq: u32, pid: u16, key: bool, pts: Option<u64>, dts: Option<u64>, pcr: Option<u64>, recv_us: i64, epoch: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(VIDEO_HDR + data.len());
    Header {
        kind: KIND_VIDEO,
        source: slot,
        flags: if key { FLAG_KEY } else { 0 },
        hdr_len: VIDEO_HDR as u16,
        codec,
        seq,
        extra: pid as u32,
        ts: pts.map(|p| p as i64).unwrap_or(-1),
    }
    .write(&mut v);
    v.extend_from_slice(&opt(dts).to_le_bytes());
    v.extend_from_slice(&opt(pcr).to_le_bytes());
    v.extend_from_slice(&recv_us.to_le_bytes());
    v.extend_from_slice(&epoch.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(data);
    v
}

/// Audio frame message.
#[allow(clippy::too_many_arguments)]
pub fn audio(
    slot: u8,
    codec: u16,
    seq: u32,
    pid: u16,
    pts: Option<u64>,
    pcr: Option<u64>,
    recv_us: i64,
    sample_rate: u32,
    channels: u16,
    samples: u16,
    epoch: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut v = Vec::with_capacity(AUDIO_HDR + data.len());
    Header {
        kind: KIND_AUDIO,
        source: slot,
        flags: FLAG_KEY,
        hdr_len: AUDIO_HDR as u16,
        codec,
        seq,
        extra: pid as u32,
        ts: pts.map(|p| p as i64).unwrap_or(-1),
    }
    .write(&mut v);
    v.extend_from_slice(&sample_rate.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&samples.to_le_bytes());
    v.extend_from_slice(&opt(pcr).to_le_bytes());
    v.extend_from_slice(&recv_us.to_le_bytes());
    v.extend_from_slice(&epoch.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(data);
    v
}

/// Timeline epoch of a video / audio message (None for 1.0 layouts).
pub fn epoch(msg: &[u8]) -> Option<u32> {
    let h = Header::parse(msg)?;
    ((h.kind == KIND_VIDEO || h.kind == KIND_AUDIO) && h.hdr_len >= 56 && msg.len() >= 52).then(|| u32::from_le_bytes(msg[48..52].try_into().unwrap()))
}

/// The receive time stamp of a video / audio message.
pub fn recv_us(msg: &[u8]) -> Option<i64> {
    recv_stamp(msg).filter(|s| s.0 != KIND_NB_AUDIO).map(|s| s.1)
}

/// Kind and receive time stamp of a message that has one (video, audio,
/// NB audio).
pub fn recv_stamp(msg: &[u8]) -> Option<(u8, i64)> {
    let h = Header::parse(msg)?;
    let at = match h.kind {
        KIND_VIDEO | KIND_AUDIO if h.hdr_len >= 48 => 40,
        KIND_NB_AUDIO if h.hdr_len >= 40 => 32,
        _ => return None,
    };
    (msg.len() >= at + 8).then(|| (h.kind, i64::from_le_bytes(msg[at..at + 8].try_into().unwrap())))
}

/// Narrowband audio message: `samples` (12 kHz mono int16) starting at
/// audio sample `counter` of the session; `gap`: audio before it is
/// missing (discontinuity flag).
#[allow(clippy::too_many_arguments)]
pub fn nb_audio(ch: u8, seq: u32, counter: u64, session: u32, rate: u32, recv_us: i64, gap: bool, samples: &[i16]) -> Vec<u8> {
    let mut v = Vec::with_capacity(NB_AUDIO_HDR + 2 * samples.len());
    Header {
        kind: KIND_NB_AUDIO,
        source: ch,
        flags: FLAG_KEY | if gap { FLAG_DISCONT } else { 0 },
        hdr_len: NB_AUDIO_HDR as u16,
        codec: FMT_S16_MONO,
        seq,
        extra: samples.len() as u32,
        ts: counter as i64,
    }
    .write(&mut v);
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&recv_us.to_le_bytes());
    v.extend_from_slice(&session.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// Narrowband signal meter message.
#[allow(clippy::too_many_arguments)]
pub fn nb_meter(ch: u8, seq: u32, session: u32, counter: u64, level: f32, peak: f32, channel: f32, agc_gain: f32, time_us: i64) -> Vec<u8> {
    let mut v = Vec::with_capacity(NB_METER_HDR);
    Header { kind: KIND_NB_METER, source: ch, flags: 0, hdr_len: NB_METER_HDR as u16, codec: 0, seq, extra: session, ts: counter as i64 }
        .write(&mut v);
    for x in [level, peak, channel, agc_gain] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.extend_from_slice(&time_us.to_le_bytes());
    v
}

/// Constellation message from (I, Q) points.
pub fn constellation(slot: u8, seq: u32, time_us: i64, raw: bool, pts: &[(i16, i16)]) -> Vec<u8> {
    let mut v = Vec::with_capacity(CONST_HDR + 4 * pts.len());
    Header {
        kind: KIND_CONSTELLATION,
        source: slot,
        flags: if raw { FLAG_RAW_CONST } else { 0 },
        hdr_len: CONST_HDR as u16,
        codec: FMT_I16_PAIRS,
        seq,
        extra: pts.len() as u32,
        ts: time_us,
    }
    .write(&mut v);
    for (i, q) in pts {
        v.extend_from_slice(&i.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
    }
    v
}

/// Spectrum sample format of a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecFormat {
    F32,
    U8,
}

/// Spectrum message: `db` (full resolution) reduced to `bins` by taking
/// the maximum of adjacent bins.
#[allow(clippy::too_many_arguments)]
pub fn spectrum(
    source: u8,
    seq: u32,
    time_us: i64,
    centre_hz: f64,
    bin_hz: f64,
    navg: u16,
    flags: u8,
    db: &[f32],
    bins: usize,
    fmt: SpecFormat,
) -> Vec<u8> {
    let bins = if bins == 0 || bins > db.len() || !db.len().is_multiple_of(bins) { db.len() } else { bins };
    let k = db.len() / bins.max(1);
    let mut v = Vec::with_capacity(SPECTRUM_HDR + 4 * bins);
    Header {
        kind: KIND_SPECTRUM,
        source,
        flags: 0,
        hdr_len: SPECTRUM_HDR as u16,
        codec: match fmt {
            SpecFormat::F32 => FMT_F32_DB,
            SpecFormat::U8 => FMT_U8_DB,
        },
        seq,
        extra: bins as u32,
        ts: time_us,
    }
    .write(&mut v);
    // bin j covers the k full-resolution bins jk .. jk + k - 1: centred
    // (k - 1) / 2 full bins above bin jk, so that bin j stays at
    // centre + (j - bins / 2) x the reduced bin width
    v.extend_from_slice(&(centre_hz + (k as f64 - 1.0) / 2.0 * bin_hz).to_le_bytes());
    v.extend_from_slice(&(bin_hz * k as f64).to_le_bytes());
    let (off, step) = match fmt {
        SpecFormat::F32 => (0.0f32, 1.0f32),
        SpecFormat::U8 => (U8_OFFSET, U8_STEP),
    };
    v.extend_from_slice(&off.to_le_bytes());
    v.extend_from_slice(&step.to_le_bytes());
    v.extend_from_slice(&navg.to_le_bytes());
    v.push(0); // unit dBFS
    v.push(flags);
    v.extend_from_slice(&0u32.to_le_bytes());
    for c in db.chunks_exact(k) {
        let m = c.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        match fmt {
            SpecFormat::F32 => v.extend_from_slice(&m.to_le_bytes()),
            SpecFormat::U8 => v.push(((m - U8_OFFSET) / U8_STEP).round().clamp(0.0, 255.0) as u8),
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let v = video(1, 2, 7, 0x100, true, Some(900), None, Some(450), 77, 5, b"abc");
        assert_eq!(v.len(), 59);
        assert_eq!(epoch(&v), Some(5));
        assert_eq!(recv_us(&v), Some(77));
        let h = Header::parse(&v).unwrap();
        assert_eq!((h.kind, h.source, h.flags, h.hdr_len, h.codec, h.seq, h.extra, h.ts), (1, 1, 1, 56, 2, 7, 0x100, 900));
        assert_eq!(i64::from_le_bytes(v[24..32].try_into().unwrap()), -1);
        assert_eq!(i64::from_le_bytes(v[32..40].try_into().unwrap()), 450);
        assert_eq!(&v[56..], b"abc");
        let a = audio(0, 16, 1, 0x101, Some(5), None, 9, 48000, 2, 1024, 6, b"xy");
        assert_eq!(a.len(), 58);
        assert_eq!(epoch(&a), Some(6));
        assert_eq!(recv_us(&a), Some(9));
        assert_eq!(u32::from_le_bytes(a[24..28].try_into().unwrap()), 48000);
        assert_eq!(u16::from_le_bytes(a[30..32].try_into().unwrap()), 1024);
        let c = constellation(0, 3, 10, false, &[(1, -1), (4096, -4096)]);
        assert_eq!(c.len(), 24 + 8);
        assert_eq!(i16::from_le_bytes([c[30], c[31]]), -4096);
        let db: Vec<f32> = (0..16).map(|i| -100.0 + i as f32).collect();
        let s = spectrum(0, 1, 2, 1e9, 10.0, 4, 0, &db, 4, SpecFormat::U8);
        assert_eq!(s.len(), 56 + 4);
        assert_eq!(f64::from_le_bytes(s[32..40].try_into().unwrap()), 40.0);
        // 4 bins of 4: bin j at centre + (j - 2) x 40 Hz; its full bins 4j..4j+3 at centre + (4j + 1.5 - 8) x 10 Hz
        assert_eq!(f64::from_le_bytes(s[24..32].try_into().unwrap()), 1e9 + 15.0);
        assert_eq!(s[56], ((-97.0 + 140.0) / 0.5) as u8);
        let s = spectrum(0, 1, 2, 1e9, 10.0, 4, 0, &db, 4096, SpecFormat::F32);
        assert_eq!(Header::parse(&s).unwrap().extra, 16);
        assert_eq!(with_flags(&v, FLAG_DISCONT)[3], FLAG_KEY | FLAG_DISCONT);
        let a = nb_audio(2, 5, 7200, 9, 12000, 123, true, &[1, -2, 3]);
        assert_eq!(a.len(), 48 + 6);
        let h = Header::parse(&a).unwrap();
        assert_eq!((h.kind, h.source, h.flags, h.hdr_len, h.codec, h.seq, h.extra, h.ts), (5, 2, 3, 48, 1, 5, 3, 7200));
        assert_eq!(u32::from_le_bytes(a[24..28].try_into().unwrap()), 12000);
        assert_eq!(u32::from_le_bytes(a[40..44].try_into().unwrap()), 9);
        assert_eq!(i16::from_le_bytes([a[50], a[51]]), -2);
        assert_eq!(recv_stamp(&a), Some((KIND_NB_AUDIO, 123)));
        assert_eq!(recv_us(&a), None);
        let m = nb_meter(1, 2, 9, 1200, -80.5, -78.0, -60.0, 42.0, 77);
        assert_eq!(m.len(), 48);
        assert_eq!(f32::from_le_bytes(m[24..28].try_into().unwrap()), -80.5);
        assert_eq!(f32::from_le_bytes(m[36..40].try_into().unwrap()), 42.0);
        assert_eq!(i64::from_le_bytes(m[40..48].try_into().unwrap()), 77);
    }
}
