//! MPEG-TS helpers (ISO/IEC 13818-1, EN 300 468): packet parsing, PSI
//! (PAT, PMT, SDT) with CRC-32, PES assembly into access units with
//! key-frame flags for H.264 / H.265 / AV1, and a constant-rate muxer for
//! one video and one audio stream with PCR and null-packet stuffing.
//!
//! Timestamps are 90 kHz units (33 bits), PCR 27 MHz.

use crate::TS_LEN;
use std::collections::{HashMap, VecDeque};

pub const SYNC: u8 = 0x47;
pub const PID_PAT: u16 = 0x0000;
pub const PID_SDT: u16 = 0x0011;
pub const PID_NULL: u16 = 0x1FFF;
const TS_MASK: u64 = (1 << 33) - 1;

/// CRC-32/MPEG-2 (poly 0x04C11DB7, init all ones, not reflected).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

// ------------------------------------------------------------------ packets

/// Adaptation field contents that matter here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdaptationField {
    pub discontinuity: bool,
    pub random_access: bool,
    /// 27 MHz.
    pub pcr: Option<u64>,
}

/// A parsed TS packet (borrowing its payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet<'a> {
    pub pid: u16,
    pub tei: bool,
    pub pusi: bool,
    pub scrambling: u8,
    pub cc: u8,
    pub af: Option<AdaptationField>,
    pub payload: &'a [u8],
}

/// Why a packet could not be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    Sync,
    Length,
    AdaptationField,
}

impl<'a> Packet<'a> {
    pub fn parse(p: &'a [u8]) -> Result<Packet<'a>, PacketError> {
        if p.len() != TS_LEN {
            return Err(PacketError::Length);
        }
        if p[0] != SYNC {
            return Err(PacketError::Sync);
        }
        let afc = (p[3] >> 4) & 3;
        let mut pos = 4;
        let mut af = None;
        if afc & 2 != 0 {
            let len = p[4] as usize;
            if len > 183 || (afc == 3 && len > 182) {
                return Err(PacketError::AdaptationField);
            }
            let mut a = AdaptationField::default();
            if len > 0 {
                let f = p[5];
                a.discontinuity = f & 0x80 != 0;
                a.random_access = f & 0x40 != 0;
                if f & 0x10 != 0 {
                    if len < 7 {
                        return Err(PacketError::AdaptationField);
                    }
                    let b = &p[6..12];
                    let base = (b[0] as u64) << 25 | (b[1] as u64) << 17 | (b[2] as u64) << 9 | (b[3] as u64) << 1 | (b[4] as u64) >> 7;
                    let ext = ((b[4] as u64 & 1) << 8) | b[5] as u64;
                    a.pcr = Some(base * 300 + ext);
                }
            }
            af = Some(a);
            pos = 5 + len;
        }
        Ok(Packet {
            pid: ((p[1] as u16 & 0x1F) << 8) | p[2] as u16,
            tei: p[1] & 0x80 != 0,
            pusi: p[1] & 0x40 != 0,
            scrambling: p[3] >> 6,
            cc: p[3] & 15,
            af,
            payload: if afc & 1 != 0 { &p[pos..] } else { &[] },
        })
    }
}

/// The null packet.
pub fn null_packet() -> [u8; TS_LEN] {
    let mut p = [0xFFu8; TS_LEN];
    p[0] = SYNC;
    p[1] = 0x1F;
    p[2] = 0xFF;
    p[3] = 0x10;
    p
}

// ------------------------------------------------------------------ PSI

/// Collects one PSI section from TS payloads of a PID.
#[derive(Debug, Clone, Default)]
pub struct SectionAssembler {
    buf: Vec<u8>,
    active: bool,
}

impl SectionAssembler {
    /// Feed one packet's payload; returns the sections (CRC checked,
    /// without the CRC) completed by it.
    pub fn push(&mut self, pusi: bool, payload: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut data = payload;
        if pusi {
            let Some((&ptr, rest)) = data.split_first() else { return out };
            let ptr = ptr as usize;
            if self.active && ptr <= rest.len() {
                self.buf.extend_from_slice(&rest[..ptr]);
                self.take(&mut out);
            }
            if ptr > rest.len() {
                self.active = false;
                return out;
            }
            data = &rest[ptr..];
            self.buf.clear();
            self.active = true;
        }
        if !self.active {
            return out;
        }
        self.buf.extend_from_slice(data);
        self.take(&mut out);
        out
    }

    fn take(&mut self, out: &mut Vec<Vec<u8>>) {
        loop {
            if self.buf.is_empty() || self.buf[0] == 0xFF {
                self.buf.clear();
                return;
            }
            if self.buf.len() < 3 {
                return;
            }
            let len = 3 + ((((self.buf[1] & 0x0F) as usize) << 8) | self.buf[2] as usize);
            if self.buf.len() < len {
                return;
            }
            let sec: Vec<u8> = self.buf.drain(..len).collect();
            if len >= 7 && crc32(&sec) == 0 {
                out.push(sec[..len - 4].to_vec());
            }
        }
    }
}

fn section(table_id: u8, id: u16, version: u8, body: &[u8]) -> Vec<u8> {
    let len = 5 + body.len() + 4;
    let mut s = vec![table_id, 0xB0 | ((len >> 8) as u8 & 0x0F), len as u8, (id >> 8) as u8, id as u8, 0xC1 | (version & 31) << 1, 0, 0];
    s.extend_from_slice(body);
    let c = crc32(&s);
    s.extend_from_slice(&c.to_be_bytes());
    s
}

/// PAT: (program number, PMT PID) pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pat {
    pub ts_id: u16,
    pub version: u8,
    pub programs: Vec<(u16, u16)>,
}

impl Pat {
    /// From a section (as [`SectionAssembler`] returns it).
    pub fn parse(s: &[u8]) -> Option<Pat> {
        if s.len() < 8 || s[0] != 0 {
            return None;
        }
        let programs = s[8..].chunks_exact(4).map(|e| (u16::from_be_bytes([e[0], e[1]]), u16::from_be_bytes([e[2], e[3]]) & 0x1FFF)).collect();
        Some(Pat { ts_id: u16::from_be_bytes([s[3], s[4]]), version: (s[5] >> 1) & 31, programs })
    }

    /// The complete section including the CRC.
    pub fn section(&self) -> Vec<u8> {
        let body: Vec<u8> = self.programs.iter().flat_map(|&(p, pid)| [(p >> 8) as u8, p as u8, 0xE0 | (pid >> 8) as u8, pid as u8]).collect();
        section(0, self.ts_id, self.version, &body)
    }
}

/// Codec of an elementary stream (from stream_type and descriptors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    Av1,
    Mpeg2Video,
    Aac,
    AacLatm,
    MpegAudio,
    Ac3,
    Opus,
    Other(u8),
}

impl Codec {
    /// stream_type and the registration descriptor needed (format id).
    pub fn stream_type(self) -> (u8, Option<[u8; 4]>) {
        match self {
            Codec::H264 => (0x1B, None),
            Codec::H265 => (0x24, None),
            Codec::Av1 => (0x06, Some(*b"AV01")),
            Codec::Mpeg2Video => (0x02, None),
            Codec::Aac => (0x0F, None),
            Codec::AacLatm => (0x11, None),
            Codec::MpegAudio => (0x04, None),
            Codec::Ac3 => (0x81, None),
            Codec::Opus => (0x06, Some(*b"Opus")),
            Codec::Other(t) => (t, None),
        }
    }

    fn from_stream_type(t: u8, reg: Option<[u8; 4]>) -> Codec {
        match (t, reg.as_ref().map(|r| &r[..])) {
            (0x1B, _) => Codec::H264,
            (0x24, _) => Codec::H265,
            (0x06, Some(b"AV01")) => Codec::Av1,
            (0x06, Some(b"Opus")) => Codec::Opus,
            (0x01 | 0x02, _) => Codec::Mpeg2Video,
            (0x0F, _) => Codec::Aac,
            (0x11, _) => Codec::AacLatm,
            (0x03 | 0x04, _) => Codec::MpegAudio,
            (0x81, _) => Codec::Ac3,
            (t, _) => Codec::Other(t),
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, Codec::H264 | Codec::H265 | Codec::Av1 | Codec::Mpeg2Video)
    }

    /// PES stream_id the muxer uses.
    pub fn stream_id(self) -> u8 {
        match self {
            c if c.is_video() => 0xE0,
            Codec::Aac | Codec::AacLatm | Codec::MpegAudio => 0xC0,
            _ => 0xBD,
        }
    }
}

/// One elementary stream of a PMT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsInfo {
    pub stream_type: u8,
    pub pid: u16,
    pub codec: Codec,
    pub descriptors: Vec<u8>,
}

/// PMT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pmt {
    pub program: u16,
    pub version: u8,
    pub pcr_pid: u16,
    pub streams: Vec<EsInfo>,
}

fn registration(desc: &[u8]) -> Option<[u8; 4]> {
    let mut d = desc;
    while d.len() >= 2 {
        let (tag, len) = (d[0], d[1] as usize);
        if d.len() < 2 + len {
            break;
        }
        if tag == 0x05 && len >= 4 {
            return Some([d[2], d[3], d[4], d[5]]);
        }
        d = &d[2 + len..];
    }
    None
}

impl Pmt {
    pub fn parse(s: &[u8]) -> Option<Pmt> {
        if s.len() < 12 || s[0] != 2 {
            return None;
        }
        let pil = ((s[10] as usize & 0x0F) << 8) | s[11] as usize;
        let mut d = s.get(12 + pil..)?;
        let prog_reg = registration(&s[12..12 + pil]);
        let mut streams = Vec::new();
        while d.len() >= 5 {
            let st = d[0];
            let pid = u16::from_be_bytes([d[1], d[2]]) & 0x1FFF;
            let il = ((d[3] as usize & 0x0F) << 8) | d[4] as usize;
            let desc = d.get(5..5 + il)?.to_vec();
            let reg = registration(&desc).or(prog_reg);
            streams.push(EsInfo { stream_type: st, pid, codec: Codec::from_stream_type(st, reg), descriptors: desc });
            d = &d[5 + il..];
        }
        Some(Pmt {
            program: u16::from_be_bytes([s[3], s[4]]),
            version: (s[5] >> 1) & 31,
            pcr_pid: u16::from_be_bytes([s[8], s[9]]) & 0x1FFF,
            streams,
        })
    }

    pub fn section(&self) -> Vec<u8> {
        let mut body = vec![0xE0 | (self.pcr_pid >> 8) as u8, self.pcr_pid as u8, 0xF0, 0];
        for e in &self.streams {
            body.extend_from_slice(&[e.stream_type, 0xE0 | (e.pid >> 8) as u8, e.pid as u8, 0xF0 | (e.descriptors.len() >> 8) as u8, e.descriptors.len() as u8]);
            body.extend_from_slice(&e.descriptors);
        }
        section(2, self.program, self.version, &body)
    }
}

/// SDT (actual TS) with one service: what DVB receivers show as the
/// service / provider name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sdt {
    pub ts_id: u16,
    pub network_id: u16,
    pub service_id: u16,
    pub provider: String,
    pub name: String,
}

impl Sdt {
    pub fn section(&self) -> Vec<u8> {
        let (p, n) = (self.provider.as_bytes(), self.name.as_bytes());
        let (p, n) = (&p[..p.len().min(64)], &n[..n.len().min(64)]);
        let mut desc = vec![0x48, (3 + p.len() + n.len()) as u8, 0x01, p.len() as u8];
        desc.extend_from_slice(p);
        desc.push(n.len() as u8);
        desc.extend_from_slice(n);
        let mut body = vec![(self.network_id >> 8) as u8, self.network_id as u8, 0xFF];
        body.extend_from_slice(&[(self.service_id >> 8) as u8, self.service_id as u8, 0xFC, 0x80 | (desc.len() >> 8) as u8, desc.len() as u8]);
        body.extend_from_slice(&desc);
        section(0x42, self.ts_id, 0, &body)
    }

    pub fn parse(s: &[u8]) -> Option<Sdt> {
        if s.len() < 16 || s[0] != 0x42 {
            return None;
        }
        let d = &s[11..];
        let service_id = u16::from_be_bytes([d[0], d[1]]);
        let dl = ((d[3] as usize & 0x0F) << 8) | d[4] as usize;
        let mut desc = d.get(5..5 + dl)?;
        while desc.len() >= 2 {
            let (tag, len) = (desc[0], desc[1] as usize);
            let body = desc.get(2..2 + len)?;
            if tag == 0x48 && len >= 3 {
                let pl = body[1] as usize;
                let provider = String::from_utf8_lossy(body.get(2..2 + pl)?).into_owned();
                let nl = *body.get(2 + pl)? as usize;
                let name = String::from_utf8_lossy(body.get(3 + pl..3 + pl + nl)?).into_owned();
                return Some(Sdt { ts_id: u16::from_be_bytes([s[3], s[4]]), network_id: u16::from_be_bytes([s[8], s[9]]), service_id, provider, name });
            }
            desc = &desc[2 + len..];
        }
        None
    }
}

// ------------------------------------------------------------------ PES

fn write_ts(prefix: u8, t: u64) -> [u8; 5] {
    let t = t & TS_MASK;
    [
        prefix << 4 | ((t >> 29) as u8 & 0x0E) | 1,
        (t >> 22) as u8,
        ((t >> 14) as u8 & 0xFE) | 1,
        (t >> 7) as u8,
        ((t << 1) as u8 & 0xFE) | 1,
    ]
}

fn read_ts(b: &[u8]) -> u64 {
    ((b[0] as u64 >> 1) & 7) << 30 | (b[1] as u64) << 22 | (b[2] as u64 >> 1) << 15 | (b[3] as u64) << 7 | b[4] as u64 >> 1
}

/// A PES packet: header fields and payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pes {
    pub stream_id: u8,
    pub pts: Option<u64>,
    pub dts: Option<u64>,
    pub data_alignment: bool,
    pub payload: Vec<u8>,
}

impl Pes {
    /// Serialise (PES_packet_length 0 when it does not fit, allowed for
    /// video only).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut h = vec![0, 0, 1, self.stream_id, 0, 0, 0x80 | if self.data_alignment { 4 } else { 0 }];
        let mut opt = Vec::new();
        match (self.pts, self.dts) {
            (Some(p), Some(d)) if d != p => {
                h.push(0xC0);
                opt.extend_from_slice(&write_ts(3, p));
                opt.extend_from_slice(&write_ts(1, d));
            }
            (Some(p), _) => {
                h.push(0x80);
                opt.extend_from_slice(&write_ts(2, p));
            }
            _ => h.push(0),
        }
        h.push(opt.len() as u8);
        h.extend_from_slice(&opt);
        let len = h.len() - 6 + self.payload.len();
        if len <= 0xFFFF {
            h[4] = (len >> 8) as u8;
            h[5] = len as u8;
        }
        h.extend_from_slice(&self.payload);
        h
    }

    /// Parse a complete PES packet.
    pub fn parse(b: &[u8]) -> Option<Pes> {
        if b.len() < 9 || b[..3] != [0, 0, 1] {
            return None;
        }
        let sid = b[3];
        let plen = u16::from_be_bytes([b[4], b[5]]) as usize;
        let end = if plen == 0 { b.len() } else { (6 + plen).min(b.len()) };
        if matches!(sid, 0xBC | 0xBE | 0xBF | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF) {
            return Some(Pes { stream_id: sid, pts: None, dts: None, data_alignment: false, payload: b[6..end].to_vec() });
        }
        let flags = b[7] >> 6;
        let hl = b[8] as usize;
        let o = &b[9..];
        if o.len() < hl || 9 + hl > end {
            return None;
        }
        let pts = (flags & 2 != 0 && hl >= 5).then(|| read_ts(&o[..5]));
        let dts = if flags == 3 && hl >= 10 { Some(read_ts(&o[5..10])) } else { pts };
        Some(Pes { stream_id: sid, pts, dts, data_alignment: b[6] & 4 != 0, payload: b[9 + hl..end].to_vec() })
    }
}

/// Start-code NAL units of an Annex B stream: (offset of the NAL header,
/// end) pairs.
pub fn nal_units(b: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { b.len() };
        while e > s && b[e - 1] == 0 {
            e -= 1; // trailing zero / 4-byte start code
        }
        out.push((s, e));
    }
    out
}

fn leb128(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &x) in b.iter().take(8).enumerate() {
        v |= ((x & 0x7F) as u64) << (7 * i);
        if x & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// Does this access unit start a coded video sequence a decoder can
/// join? H.264: IDR slice (5); H.265: IRAP (16..=23); AV1: a sequence
/// header OBU or a key-frame frame header (assumes
/// reduced_still_picture_header = 0); MPEG-2: a sequence header.
pub fn is_keyframe(codec: Codec, au: &[u8]) -> bool {
    match codec {
        Codec::H264 => nal_units(au).iter().any(|&(s, e)| e > s && au[s] & 0x1F == 5),
        Codec::H265 => nal_units(au).iter().any(|&(s, e)| e > s && (16..=23).contains(&((au[s] >> 1) & 0x3F))),
        Codec::Mpeg2Video => au.windows(4).any(|w| w == [0, 0, 1, 0xB3]),
        Codec::Av1 => {
            let mut b = au;
            while let Some(&h) = b.first() {
                let typ = (h >> 3) & 15;
                let ext = h & 4 != 0;
                let has_size = h & 2 != 0;
                let hl = 1 + ext as usize;
                let (size, sl) = if has_size {
                    match b.get(hl..).and_then(leb128) {
                        Some(v) => v,
                        None => return false,
                    }
                } else {
                    ((b.len() - hl) as u64, 0)
                };
                let start = hl + sl;
                let Some(body) = b.get(start..start + size as usize) else { return false };
                match typ {
                    1 => return true,
                    3 | 6 => {
                        // show_existing_frame (1) = 0, frame_type (2) = KEY_FRAME
                        if let Some(&f) = body.first() {
                            if f & 0x80 == 0 && (f >> 5) & 3 == 0 {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
                b = &b[start + size as usize..];
            }
            false
        }
        _ => true,
    }
}

/// Does the data start with an AV1 temporal-delimiter OBU (obu_type 2,
/// forbidden and reserved bits 0, empty payload)? Every temporal unit in
/// the low-overhead format starts with one.
pub fn starts_with_temporal_delimiter(b: &[u8]) -> bool {
    let Some(&h) = b.first() else { return false };
    if h & 0x81 != 0 || (h >> 3) & 15 != 2 {
        return false;
    }
    let hl = 1 + ((h >> 2) & 1) as usize;
    if h & 2 != 0 {
        matches!(b.get(hl..).and_then(leb128), Some((0, _)))
    } else {
        b.len() == hl
    }
}

/// A complete access unit (one PES) from the demuxer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    pub pid: u16,
    pub codec: Codec,
    pub pts: Option<u64>,
    pub dts: Option<u64>,
    /// Key frame (video) by [`is_keyframe`], or the TS random access
    /// indicator; always true for audio.
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Default)]
struct PesState {
    buf: Vec<u8>,
    rai: bool,
    cc: Option<u8>,
    broken: bool,
}

/// Demuxer counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DemuxStats {
    pub packets: u64,
    pub errors: u64,
    pub cc_errors: u64,
    pub access_units: u64,
    pub dropped_aus: u64,
}

/// TS demuxer: follows PAT -> first program's PMT -> its elementary
/// streams, assembles PES into access units. Also reads the SDT. AV1 as
/// FFmpeg writes it (private data, no registration descriptor) is
/// recognised from the data, see [`Demux::codec`].
#[derive(Debug, Default)]
pub struct Demux {
    pub pat: Option<Pat>,
    pub pmt: Option<Pmt>,
    pub sdt: Option<Sdt>,
    /// Last PCR seen on the PCR PID.
    pub last_pcr: Option<u64>,
    pub stats: DemuxStats,
    psi: HashMap<u16, SectionAssembler>,
    pes: HashMap<u16, PesState>,
    /// codecs recognised from the data (AV1 without a registration descriptor)
    sniffed: HashMap<u16, Codec>,
}

impl Demux {
    pub fn new() -> Demux {
        Demux::default()
    }

    /// Codec of an elementary stream: from the PMT, or recognised from the
    /// data (AV1 as private data, stream_type 0x06 without the 'AV01'
    /// registration descriptor, recognised by its temporal-delimiter OBU).
    pub fn codec(&self, pid: u16) -> Option<Codec> {
        let pmt = self.pmt.as_ref()?.streams.iter().find(|e| e.pid == pid)?.codec;
        Some(match pmt {
            Codec::Other(0x06) => self.sniffed.get(&pid).copied().unwrap_or(pmt),
            c => c,
        })
    }

    fn finish(&mut self, pid: u16, sink: &mut dyn FnMut(AccessUnit)) {
        let Some(st) = self.pes.get_mut(&pid) else { return };
        if st.buf.is_empty() {
            return;
        }
        let buf = std::mem::take(&mut st.buf);
        let (rai, broken) = (st.rai, st.broken);
        st.broken = false;
        st.rai = false;
        let mut codec = self.codec(pid).unwrap_or(Codec::Other(0));
        match Pes::parse(&buf) {
            Some(p) if !broken => {
                // AV1 the way FFmpeg writes it: stream_type 0x06 without the
                // 'AV01' registration, each PES a temporal unit
                if codec == Codec::Other(0x06) && starts_with_temporal_delimiter(&p.payload) {
                    codec = Codec::Av1;
                    self.sniffed.insert(pid, codec);
                }
                self.stats.access_units += 1;
                let keyframe = if codec.is_video() { is_keyframe(codec, &p.payload) || rai } else { true };
                sink(AccessUnit { pid, codec, pts: p.pts, dts: p.dts, keyframe, data: p.payload });
            }
            _ => self.stats.dropped_aus += 1,
        }
    }

    /// Feed one packet; complete access units go to `sink`.
    pub fn push(&mut self, pkt: &[u8], sink: &mut dyn FnMut(AccessUnit)) {
        self.stats.packets += 1;
        let p = match Packet::parse(pkt) {
            Ok(p) if !p.tei => p,
            _ => {
                self.stats.errors += 1;
                return;
            }
        };
        if p.pid == PID_NULL {
            return;
        }
        if let Some(pcr) = p.af.and_then(|a| a.pcr) {
            if self.pmt.as_ref().is_some_and(|m| m.pcr_pid == p.pid) {
                self.last_pcr = Some(pcr);
            }
        }
        let pmt_pid = self.pat.as_ref().and_then(|pat| pat.programs.iter().find(|e| e.0 != 0).map(|e| e.1));
        if p.pid == PID_PAT || Some(p.pid) == pmt_pid || p.pid == PID_SDT {
            let secs = self.psi.entry(p.pid).or_default().push(p.pusi, p.payload);
            for s in secs {
                match s[0] {
                    0x00 => self.pat = Pat::parse(&s),
                    0x02 => self.pmt = Pmt::parse(&s),
                    0x42 => self.sdt = Sdt::parse(&s).or(self.sdt.take()),
                    _ => {}
                }
            }
            return;
        }
        if !self.pmt.as_ref().is_some_and(|m| m.streams.iter().any(|e| e.pid == p.pid)) {
            return;
        }
        // continuity (payload packets only; a duplicate is ignored)
        let st = self.pes.entry(p.pid).or_default();
        if !p.payload.is_empty() {
            if let Some(prev) = st.cc {
                if p.cc == prev && !p.pusi {
                    return;
                }
                if p.cc != (prev + 1) & 15 && !p.af.is_some_and(|a| a.discontinuity) {
                    self.stats.cc_errors += 1;
                    st.broken = true;
                }
            }
            st.cc = Some(p.cc);
        }
        if p.pusi {
            self.finish(p.pid, sink);
        }
        let st = self.pes.get_mut(&p.pid).unwrap();
        if p.pusi {
            st.rai = p.af.is_some_and(|a| a.random_access);
            st.broken = false;
        } else if st.buf.is_empty() {
            return; // no start seen
        }
        st.buf.extend_from_slice(p.payload);
        // bounded PES complete?
        if st.buf.len() >= 6 {
            let l = u16::from_be_bytes([st.buf[4], st.buf[5]]) as usize;
            if l != 0 && st.buf.len() >= 6 + l {
                self.finish(p.pid, sink);
            }
        }
    }

    /// Flush the PES in progress (end of stream).
    pub fn flush(&mut self, sink: &mut dyn FnMut(AccessUnit)) {
        let pids: Vec<u16> = self.pes.keys().copied().collect();
        for pid in pids {
            self.finish(pid, sink);
        }
    }
}

// ------------------------------------------------------------------ muxer

/// Muxer set-up.
#[derive(Debug, Clone, PartialEq)]
pub struct MuxConfig {
    /// Total TS rate, bit/s (use the DVB-S2 useful bit rate).
    pub rate_bps: f64,
    pub ts_id: u16,
    pub program: u16,
    pub pmt_pid: u16,
    pub video: Option<(u16, Codec)>,
    pub audio: Option<(u16, Codec)>,
    /// PAT / PMT repetition, ms (TR 101 290: at most 500).
    pub psi_interval_ms: f64,
    /// SDT repetition, ms (TR 101 290: at most 2000): the SDT goes out
    /// with every k-th PAT / PMT, k = round(this / `psi_interval_ms`), at
    /// least 1 (0: with every PAT / PMT).
    pub sdt_interval_ms: f64,
    /// PCR repetition, ms (DVB: at most 40).
    pub pcr_interval_ms: f64,
    /// Decode time of the first access unit after its arrival, ms: the
    /// muxer maps the input timestamps so that DTS = arrival PCR + delay.
    pub delay_ms: f64,
    /// (provider, service name) for the SDT (None: no SDT).
    pub service: Option<(String, String)>,
    /// Audio channels, for the Opus channel configuration descriptor of
    /// the PMT (DVB extension descriptor 0x7F, tag 0x80, as ffmpeg writes
    /// it; 0 = none).
    pub audio_channels: u8,
}

impl Default for MuxConfig {
    fn default() -> Self {
        MuxConfig {
            rate_bps: 1e6,
            ts_id: 1,
            program: 1,
            pmt_pid: 0x1000,
            video: Some((0x100, Codec::H264)),
            audio: Some((0x101, Codec::Aac)),
            psi_interval_ms: 100.0,
            sdt_interval_ms: 0.0,
            pcr_interval_ms: 30.0,
            delay_ms: 500.0,
            service: None,
            audio_channels: 2,
        }
    }
}

struct MuxStream {
    pid: u16,
    codec: Codec,
    cc: u8,
    /// (PES bytes, DTS for scheduling, key frame)
    queue: VecDeque<(Vec<u8>, u64, bool)>,
    /// bytes of the head PES already sent
    pos: usize,
}

/// The PAT / PMT repetition of the muxer, in packets, for an interval
/// (ms) at a TS rate: a due PCR may delay a repetition by a packet, so one
/// packet less than the interval keeps every gap within it.
pub fn psi_period(interval_ms: f64, rate_bps: f64) -> u64 {
    let pkt_s = TS_LEN as f64 * 8.0 / rate_bps;
    ((interval_ms * 1e-3 / pkt_s) as u64).saturating_sub(1).max(1)
}

/// Constant-rate muxer: one program, up to one video and one audio stream.
pub struct Muxer {
    cfg: MuxConfig,
    packets: u64,
    streams: Vec<MuxStream>,
    pcr_pid: u16,
    /// (PID, section, continuity counter)
    psi: Vec<(u16, Vec<u8>, u8)>,
    psi_idx: usize,
    /// Tables of the current repetition (PAT + PMT, or + SDT).
    psi_now: usize,
    /// The SDT goes with every `sdt_every`-th repetition.
    sdt_every: u64,
    psi_reps: u64,
    next_psi: u64,
    next_pcr: u64,
    psi_period: u64,
    pcr_period: u64,
    offset: Option<i64>,
    pub nulls: u64,
    /// Access units (video, audio PES) whose last packet left after their
    /// DTS (a decoder would have to wait for them).
    pub late_video: u64,
    pub late_audio: u64,
}

impl Muxer {
    pub fn new(cfg: MuxConfig) -> Muxer {
        let mut streams = Vec::new();
        let mut es = Vec::new();
        for (pid, codec) in [cfg.video, cfg.audio].into_iter().flatten() {
            let (st, reg) = codec.stream_type();
            let mut descriptors = reg.map(|r| [vec![0x05, 4], r.to_vec()].concat()).unwrap_or_default();
            if codec == Codec::Opus && cfg.audio_channels > 0 {
                // DVB extension descriptor, tag 0x80: channel_config_code
                descriptors.extend_from_slice(&[0x7F, 2, 0x80, cfg.audio_channels.min(8)]);
            }
            es.push(EsInfo { stream_type: st, pid, codec, descriptors });
            streams.push(MuxStream { pid, codec, cc: 0, queue: VecDeque::new(), pos: 0 });
        }
        let pcr_pid = streams.first().map(|s| s.pid).unwrap_or(PID_NULL);
        let pat = Pat { ts_id: cfg.ts_id, version: 0, programs: vec![(cfg.program, cfg.pmt_pid)] };
        let pmt = Pmt { program: cfg.program, version: 0, pcr_pid, streams: es };
        let mut psi = vec![(PID_PAT, pat.section(), 0), (cfg.pmt_pid, pmt.section(), 0)];
        assert!(psi.iter().all(|p| p.1.len() <= 183), "PSI section too long");
        if let Some((prov, name)) = &cfg.service {
            let sdt = Sdt { ts_id: cfg.ts_id, network_id: 1, service_id: cfg.program, provider: prov.clone(), name: name.clone() };
            psi.push((PID_SDT, sdt.section(), 0));
        }
        let pkt_s = TS_LEN as f64 * 8.0 / cfg.rate_bps;
        let sdt_every = if cfg.sdt_interval_ms > 0.0 { (cfg.sdt_interval_ms / cfg.psi_interval_ms).round().max(1.0) as u64 } else { 1 };
        Muxer {
            psi_period: psi_period(cfg.psi_interval_ms, cfg.rate_bps),
            sdt_every,
            psi_reps: 0,
            pcr_period: ((cfg.pcr_interval_ms * 1e-3 / pkt_s) as u64).max(1),
            cfg,
            packets: 0,
            streams,
            pcr_pid,
            psi_idx: psi.len(),
            psi_now: psi.len(),
            // the stream starts with the tables, then the first PCR
            next_pcr: psi.len() as u64,
            psi,
            next_psi: 0,
            offset: None,
            nulls: 0,
            late_video: 0,
            late_audio: 0,
        }
    }

    /// Packets output so far.
    pub fn packets(&self) -> u64 {
        self.packets
    }

    /// PCR (27 MHz) of a byte position in the output.
    pub fn pcr_at_byte(&self, byte: u64) -> u64 {
        (byte as u128 * 8 * 27_000_000 / self.cfg.rate_bps as u128) as u64
    }

    /// Current time of the mux clock, 90 kHz.
    pub fn now_90k(&self) -> u64 {
        self.pcr_at_byte(self.packets * TS_LEN as u64) / 300
    }

    /// Advance the mux clock by `n` packet times without output (the
    /// transmitter sent dummy PLFRAMEs instead: the PCRs keep following the
    /// air time). Continuity counters are not touched.
    pub fn skip_packets(&mut self, n: u64) {
        self.packets += n;
    }

    /// Map the input timestamps with this offset (90 kHz units) instead of
    /// the one the first access unit would set: with 0 the timestamps given
    /// are mux-clock time (DTS = PCR at which the AU must be decoded).
    pub fn set_ts_offset(&mut self, off: i64) {
        self.offset = Some(off);
    }

    /// The muxer's configuration.
    pub fn config(&self) -> &MuxConfig {
        &self.cfg
    }

    /// Bytes waiting (all streams).
    pub fn queued_bytes(&self) -> usize {
        self.streams.iter().map(|s| s.queue.iter().map(|q| q.0.len()).sum::<usize>() - s.pos).sum()
    }

    fn map_ts(&mut self, dts: u64) -> i64 {
        let now = self.now_90k() as i64;
        let delay = (self.cfg.delay_ms * 90.0) as i64;
        *self.offset.get_or_insert(now + delay - dts as i64)
    }

    fn push(&mut self, video: bool, data: &[u8], pts: u64, dts: Option<u64>, key: bool) {
        let idx = if video { 0 } else { self.streams.len() - 1 };
        let Some(codec) = self.streams.get(idx).map(|s| s.codec) else { return };
        if codec.is_video() != video {
            return;
        }
        let off = self.map_ts(dts.unwrap_or(pts));
        let m = |t: u64| ((t as i64 + off) as u64) & TS_MASK;
        let pes = Pes { stream_id: codec.stream_id(), pts: Some(m(pts)), dts: dts.map(m), data_alignment: true, payload: data.to_vec() };
        let sched = (dts.unwrap_or(pts) as i64 + off) as u64;
        self.streams[idx].queue.push_back((pes.to_bytes(), sched, key));
    }

    /// Queue a video access unit (90 kHz timestamps of the encoder's clock).
    pub fn push_video(&mut self, au: &[u8], pts: u64, dts: Option<u64>, keyframe: bool) {
        self.push(true, au, pts, dts, keyframe);
    }

    /// Queue an audio frame.
    pub fn push_audio(&mut self, frame: &[u8], pts: u64) {
        self.push(false, frame, pts, None, true);
    }

    fn header(pkt: &mut [u8; TS_LEN], pid: u16, pusi: bool, afc: u8, cc: u8) {
        pkt[0] = SYNC;
        pkt[1] = (pusi as u8) << 6 | (pid >> 8) as u8;
        pkt[2] = pid as u8;
        pkt[3] = afc << 4 | (cc & 15);
    }

    /// Write `n` packets (the constant-rate output) to `out`.
    pub fn fill(&mut self, n: usize, out: &mut Vec<u8>) {
        for _ in 0..n {
            let mut pkt = [0xFFu8; TS_LEN];
            self.next_packet(&mut pkt);
            out.extend_from_slice(&pkt);
            self.packets += 1;
        }
    }

    fn next_packet(&mut self, pkt: &mut [u8; TS_LEN]) {
        let n = self.packets;
        let pcr_due = n >= self.next_pcr && self.pcr_pid != PID_NULL;
        let pcr = self.pcr_at_byte(n * TS_LEN as u64 + 10);
        // PSI: the tables back to back, every psi_period packets, the SDT
        // (the last table) with every sdt_every-th repetition (a due PCR
        // goes first)
        if !pcr_due && (self.psi_idx < self.psi_now || n >= self.next_psi) {
            if self.psi_idx >= self.psi_now {
                self.psi_idx = 0;
                self.next_psi = n + self.psi_period;
                self.psi_now = if self.psi.len() > 2 && !self.psi_reps.is_multiple_of(self.sdt_every) { 2 } else { self.psi.len() };
                self.psi_reps += 1;
            }
            let (pid, sec, cc) = &mut self.psi[self.psi_idx];
            Self::header(pkt, *pid, true, 1, *cc);
            *cc = (*cc + 1) & 15;
            pkt[4] = 0; // pointer field
            pkt[5..5 + sec.len()].copy_from_slice(sec);
            self.psi_idx += 1;
            return;
        }
        // PCR due: the PCR stream if it has data, else a PCR-only packet;
        // otherwise the stream whose head PES has the earliest DTS
        let pick = if pcr_due {
            (0..self.streams.len()).find(|&i| self.streams[i].pid == self.pcr_pid && !self.streams[i].queue.is_empty())
        } else {
            (0..self.streams.len()).filter(|&i| !self.streams[i].queue.is_empty()).min_by_key(|&i| self.streams[i].queue[0].1)
        };
        let Some(i) = pick else {
            if pcr_due {
                // adaptation field only, with the PCR
                let s = self.streams.iter().find(|s| s.pid == self.pcr_pid).unwrap();
                // no payload: the continuity counter does not advance
                Self::header(pkt, s.pid, false, 2, s.cc.wrapping_sub(1));
                pkt[4] = 183;
                pkt[5] = 0x10;
                write_pcr(&mut pkt[6..12], pcr);
                self.next_pcr = n + self.pcr_period;
            } else {
                *pkt = null_packet();
                self.nulls += 1;
            }
            return;
        };
        // the end of this packet, 90 kHz (against the DTS of a PES it ends)
        let end90 = self.pcr_at_byte((n + 1) * TS_LEN as u64) / 300;
        let s = &mut self.streams[i];
        let (data, _, key) = &s.queue[0];
        let start = s.pos == 0;
        let remaining = data.len() - s.pos;
        let with_pcr = pcr_due && s.pid == self.pcr_pid;
        let rai = start && *key && s.codec.is_video();
        let mut af: Vec<u8> = Vec::new();
        if with_pcr || rai {
            let mut f = 0u8;
            if rai {
                f |= 0x40;
            }
            if with_pcr {
                f |= 0x10;
            }
            af.push(f);
            if with_pcr {
                let mut b = [0u8; 6];
                write_pcr(&mut b, pcr);
                af.extend_from_slice(&b);
            }
        }
        let room = 184 - if af.is_empty() { 0 } else { 1 + af.len() };
        let take = remaining.min(room);
        if take < room {
            // stuff: adaptation field grows to fill the packet
            if af.is_empty() {
                af.push(0);
                // AF length byte alone (length 0) when one byte is missing
                if room - take == 1 {
                    af.clear();
                }
            }
            let stuff = 184 - take - 1 - af.len();
            af.extend(std::iter::repeat_n(0xFF, stuff));
        }
        let afc = if af.is_empty() && take == 184 { 1 } else { 3 };
        Self::header(pkt, s.pid, start, afc, s.cc);
        s.cc = (s.cc + 1) & 15;
        let mut pos = 4;
        if afc == 3 {
            pkt[4] = af.len() as u8;
            pkt[5..5 + af.len()].copy_from_slice(&af);
            pos = 5 + af.len();
        }
        pkt[pos..pos + take].copy_from_slice(&data[s.pos..s.pos + take]);
        debug_assert_eq!(pos + take, TS_LEN);
        s.pos += take;
        if s.pos == data.len() {
            let (_, sched, _) = s.queue.pop_front().unwrap();
            s.pos = 0;
            if end90 > sched {
                if s.codec.is_video() {
                    self.late_video += 1;
                } else {
                    self.late_audio += 1;
                }
            }
        }
        if with_pcr {
            self.next_pcr = n + self.pcr_period;
        }
    }
}

/// One Opus packet as an access unit of an Opus PES in TS (the Opus TS
/// mapping ffmpeg and the receivers use): `opus_control_header` (0x7FE, no trim, no
/// extension) and `au_size` in 0xFF-continued bytes, then the packet.
/// Several may be concatenated in one PES.
pub fn opus_ts_au(packet: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(packet.len() + 3 + packet.len() / 255);
    v.extend_from_slice(&[0x7F, 0xE0]);
    let mut n = packet.len();
    while n >= 255 {
        v.push(0xFF);
        n -= 255;
    }
    v.push(n as u8);
    v.extend_from_slice(packet);
    v
}

fn write_pcr(b: &mut [u8], pcr: u64) {
    let base = (pcr / 300) & TS_MASK;
    let ext = pcr % 300;
    b[0] = (base >> 25) as u8;
    b[1] = (base >> 17) as u8;
    b[2] = (base >> 9) as u8;
    b[3] = (base >> 1) as u8;
    b[4] = ((base & 1) as u8) << 7 | 0x7E | (ext >> 8) as u8;
    b[5] = ext as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_check() {
        assert_eq!(crc32(b"123456789"), 0x0376E6E7);
    }

    #[test]
    fn pes_roundtrip() {
        for (pts, dts) in [(Some(0u64), None), (Some(TS_MASK), Some(TS_MASK - 3003)), (Some(123456789), Some(123450000)), (None, None)] {
            let p = Pes { stream_id: 0xE0, pts, dts, data_alignment: true, payload: (0..1000u32).map(|v| v as u8).collect() };
            let q = Pes::parse(&p.to_bytes()).unwrap();
            assert_eq!(q.pts, pts);
            assert_eq!(q.dts, dts.or(pts));
            assert_eq!(q.payload, p.payload);
        }
    }

    #[test]
    fn keyframes() {
        let h264_idr = [0, 0, 0, 1, 0x09, 0xF0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x65, 0x88];
        let h264_p = [0, 0, 0, 1, 0x09, 0xF0, 0, 0, 1, 0x41, 0x9A];
        assert!(is_keyframe(Codec::H264, &h264_idr));
        assert!(!is_keyframe(Codec::H264, &h264_p));
        let h265_idr = [0, 0, 1, 0x46, 1, 0x10, 0, 0, 1, 0x26, 1, 0xAF]; // AUD, IDR_W_RADL (19)
        let h265_trail = [0, 0, 1, 0x46, 1, 0x10, 0, 0, 1, 0x02, 1, 0xD0];
        assert!(is_keyframe(Codec::H265, &h265_idr));
        assert!(!is_keyframe(Codec::H265, &h265_trail));
        // AV1: temporal delimiter (2), sequence header (1)
        let av1_key = [0x12, 0, 0x0A, 3, 0, 0, 0];
        // temporal delimiter, frame OBU (6) with frame_type INTER (1)
        let av1_inter = [0x12, 0, 0x32, 2, 0x20, 0];
        let av1_key_frame = [0x12, 0, 0x32, 2, 0x10, 0]; // KEY_FRAME, show_frame
        assert!(is_keyframe(Codec::Av1, &av1_key));
        assert!(!is_keyframe(Codec::Av1, &av1_inter));
        assert!(is_keyframe(Codec::Av1, &av1_key_frame));
        assert!(starts_with_temporal_delimiter(&av1_key) && starts_with_temporal_delimiter(&av1_inter));
        assert!(!starts_with_temporal_delimiter(&h264_idr) && !starts_with_temporal_delimiter(&[0x12, 1, 0]));
    }

    fn fake_au(k: u32, key: bool) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x09, 0xF0, 0, 0, 1, if key { 0x65 } else { 0x41 }];
        v.extend((0..(300 + k * 997 % 6000)).map(|i| (i * 7 + k) as u8 | 1));
        v
    }

    #[test]
    fn mux_demux_roundtrip() {
        let cfg = MuxConfig { rate_bps: 2e6, service: Some(("M0PZH".into(), "PlutoSAT".into())), ..Default::default() };
        let mut mux = Muxer::new(cfg.clone());
        let mut ts = Vec::new();
        let mut sent = Vec::new();
        // 25 fps video, AAC frames every 1024/48000 s, delivered in real time
        let mut t_audio = 0u64;
        for k in 0..100u32 {
            let pts = 10_000 + k as u64 * 3600;
            let au = fake_au(k, k % 25 == 0);
            mux.push_video(&au, pts + 3600, Some(pts), k % 25 == 0);
            sent.push((0x100, au, k % 25 == 0));
            while t_audio < (k as u64 + 1) * 3600 {
                let fr: Vec<u8> = (0..200).map(|i| (i + t_audio) as u8).collect();
                mux.push_audio(&fr, 10_000 + t_audio);
                sent.push((0x101, fr, true));
                t_audio += 1920;
            }
            // one frame time of packets
            let n = (2e6 / 25.0 / 1504.0) as usize;
            mux.fill(n, &mut ts);
        }
        mux.fill(2000, &mut ts);
        // demux
        let mut d = Demux::new();
        let mut got = Vec::new();
        for p in ts.chunks_exact(TS_LEN) {
            d.push(p, &mut |au| got.push(au));
        }
        d.flush(&mut |au| got.push(au));
        assert_eq!(d.stats.cc_errors, 0);
        assert_eq!(d.sdt.as_ref().unwrap().name, "PlutoSAT");
        assert_eq!(d.pmt.as_ref().unwrap().streams.len(), 2);
        let mut v_sent: Vec<_> = sent.iter().filter(|s| s.0 == 0x100).collect();
        let mut a_sent: Vec<_> = sent.iter().filter(|s| s.0 == 0x101).collect();
        let v_got: Vec<_> = got.iter().filter(|a| a.pid == 0x100).collect();
        let a_got: Vec<_> = got.iter().filter(|a| a.pid == 0x101).collect();
        v_sent.truncate(v_got.len());
        a_sent.truncate(a_got.len());
        assert_eq!(v_got.len(), 100);
        assert!(a_got.len() >= 180);
        for (s, g) in v_sent.iter().zip(&v_got) {
            assert_eq!(s.1, g.data);
            assert_eq!(s.2, g.keyframe);
            assert_eq!(g.codec, Codec::H264);
        }
        for (s, g) in a_sent.iter().zip(&a_got) {
            assert_eq!(s.1, g.data);
        }
        // timestamps keep their spacing; PTS - DTS preserved
        assert_eq!(v_got[1].dts.unwrap() - v_got[0].dts.unwrap(), 3600);
        assert_eq!(v_got[0].pts.unwrap() - v_got[0].dts.unwrap(), 3600);
        assert_eq!(a_got[1].pts.unwrap() - a_got[0].pts.unwrap(), 1920);
    }

    #[test]
    fn mux_timing() {
        let cfg = MuxConfig { rate_bps: 1_000_000.0, ..Default::default() };
        let mut mux = Muxer::new(cfg);
        let mut ts = Vec::new();
        mux.push_video(&fake_au(1, true), 0, None, true);
        mux.fill(5000, &mut ts);
        // PCR = byte time at 27 MHz; spacing <= 30 ms; PSI every 100 ms
        let (mut last_pcr, mut pat) = (None::<(usize, u64)>, Vec::new());
        for (k, p) in ts.chunks_exact(TS_LEN).enumerate() {
            let pk = Packet::parse(p).unwrap();
            if let Some(pcr) = pk.af.and_then(|a| a.pcr) {
                let exp = ((k * TS_LEN + 10) as u128 * 8 * 27_000_000 / 1_000_000) as u64;
                assert_eq!(pcr, exp);
                if let Some((k0, _)) = last_pcr {
                    assert!((k - k0) as f64 * 1504.0 / 1e6 <= 0.0301);
                }
                last_pcr = Some((k, pcr));
            }
            if pk.pid == 0 {
                pat.push(k);
            }
        }
        assert!(pat.windows(2).all(|w| {
            let dt = (w[1] - w[0]) as f64 * 1504.0 / 1e6;
            dt <= 0.1 && dt > 0.1 - 0.0035
        }));
        assert!(mux.nulls > 4000);
        assert_eq!(ts.len(), 5000 * TS_LEN);
    }

    #[test]
    fn sdt_slower_than_pat_pmt() {
        // 43.6 kbit/s (33 kS/s QPSK 2/3): PAT / PMT every 0.5 s, the SDT every 2 s
        let rate = 43591.0;
        let cfg = MuxConfig { rate_bps: rate, psi_interval_ms: 500.0, sdt_interval_ms: 2000.0, pcr_interval_ms: 104.0, service: Some(("A".into(), "B".into())), ..Default::default() };
        let mut mux = Muxer::new(cfg);
        let mut ts = Vec::new();
        mux.fill((10.0 * rate / 1504.0) as usize, &mut ts);
        let at = |pid: u16| -> Vec<f64> {
            ts.chunks_exact(TS_LEN).enumerate().filter(|(_, p)| Packet::parse(p).unwrap().pid == pid).map(|(k, _)| k as f64 * 1504.0 / rate).collect()
        };
        for (pid, want, n) in [(PID_PAT, 0.5, 20), (0x1000, 0.5, 20), (PID_SDT, 2.0, 5)] {
            let t = at(pid);
            assert!(t.len() >= n && t.len() <= n + 3, "PID {pid:#x}: {t:?}");
            // at most the interval, a few packets (34.5 ms each) below it
            assert!(t.windows(2).all(|w| w[1] - w[0] <= want && w[1] - w[0] > 0.85 * want), "PID {pid:#x}: {t:?}");
        }
        let mut d = Demux::new();
        for p in ts.chunks_exact(TS_LEN) {
            d.push(p, &mut |_| {});
        }
        assert_eq!(d.stats.cc_errors, 0);
        assert_eq!(d.sdt.as_ref().unwrap().name, "B");
    }

    #[test]
    fn skip_keeps_pcr_on_air_time_and_opus_au() {
        let mut mux = Muxer::new(MuxConfig { rate_bps: 1e6, audio: Some((0x101, Codec::Opus)), audio_channels: 1, ..Default::default() });
        mux.set_ts_offset(0);
        let mut ts = Vec::new();
        mux.fill(100, &mut ts);
        mux.skip_packets(50);
        mux.push_video(&fake_au(0, true), 30_000, None, true);
        mux.fill(200, &mut ts);
        let mut pcrs = vec![];
        for (k, p) in ts.chunks_exact(TS_LEN).enumerate() {
            if let Some(pcr) = Packet::parse(p).unwrap().af.and_then(|a| a.pcr) {
                let pos = if k >= 100 { k + 50 } else { k };
                assert_eq!(pcr, ((pos * TS_LEN + 10) as u128 * 8 * 27_000_000 / 1_000_000) as u64);
                pcrs.push(pcr);
            }
        }
        assert!(pcrs.len() > 5);
        let mut d = Demux::new();
        let mut got = vec![];
        for p in ts.chunks_exact(TS_LEN) {
            d.push(p, &mut |au| got.push(au));
        }
        d.flush(&mut |au| got.push(au));
        assert_eq!(d.stats.cc_errors, 0);
        assert_eq!(got[0].pts, Some(30_000), "offset 0: the timestamps as given");
        let es = &d.pmt.as_ref().unwrap().streams[1];
        assert_eq!(es.codec, Codec::Opus);
        assert!(es.descriptors.windows(4).any(|w| w == [0x7F, 2, 0x80, 1]));
        let a = opus_ts_au(&[0xFC; 300]);
        assert_eq!(&a[..4], &[0x7F, 0xE0, 0xFF, 45]);
        assert_eq!(a.len(), 304);
    }

    #[test]
    fn demux_cc_error_drops_au() {
        let mut mux = Muxer::new(MuxConfig { audio: None, ..Default::default() });
        let mut ts = Vec::new();
        for k in 0..10 {
            mux.push_video(&fake_au(k, k == 0), k as u64 * 3600, None, k == 0);
            mux.fill(80, &mut ts);
        }
        // drop one video payload packet in the middle
        let pkts: Vec<&[u8]> = ts.chunks_exact(TS_LEN).collect();
        let victim = pkts
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let q = Packet::parse(p).unwrap();
                q.pid == 0x100 && !q.payload.is_empty() && !q.pusi
            })
            .nth(30)
            .unwrap()
            .0;
        let mut d = Demux::new();
        let mut got = Vec::new();
        for (k, p) in pkts.iter().enumerate() {
            if k != victim {
                d.push(p, &mut |au| got.push(au));
            }
        }
        d.flush(&mut |au| got.push(au));
        assert_eq!(d.stats.cc_errors, 1);
        assert_eq!(d.stats.dropped_aus, 1);
        assert_eq!(got.len(), 9);
    }
}
