//! Elementary-stream helpers for the browser path (not in plutosat-dsp):
//!
//! * WebCodecs codec strings from the bitstream: H.264 (SPS), H.265 (SPS
//!   profile_tier_level, ISO/IEC 14496-15 Annex E), AV1 (sequence header
//!   OBU, AV1-ISOBMFF "av01.P.LLT.DD"),
//! * splitting a PES payload into audio frames: AAC ADTS, MPEG audio
//!   (layers I-III), Opus in TS (control headers removed), with the
//!   number of samples of each frame for its PTS.

use plutosat_dsp::mpegts::{nal_units, Codec};

/// Protocol codec ids (api.md 3.4).
pub fn codec_id(c: Codec) -> u16 {
    match c {
        Codec::H264 => 1,
        Codec::H265 => 2,
        Codec::Av1 => 3,
        Codec::Mpeg2Video => 4,
        Codec::Aac => 16,
        Codec::AacLatm => 17,
        Codec::MpegAudio => 18,
        Codec::Opus => 19,
        Codec::Ac3 => 20,
        Codec::Other(_) => 0,
    }
}

pub fn codec_name(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "h264",
        Codec::H265 => "h265",
        Codec::Av1 => "av1",
        Codec::Mpeg2Video => "mpeg2video",
        Codec::Aac => "aac",
        Codec::AacLatm => "aac_latm",
        Codec::MpegAudio => "mpeg_audio",
        Codec::Opus => "opus",
        Codec::Ac3 => "ac3",
        Codec::Other(_) => "other",
    }
}

/// NAL payload with emulation prevention bytes (00 00 03) removed.
pub fn unescape_rbsp(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut zeros = 0;
    for &x in b {
        if zeros >= 2 && x == 3 {
            zeros = 0;
            continue;
        }
        zeros = if x == 0 { zeros + 1 } else { 0 };
        out.push(x);
    }
    out
}

/// WebCodecs codec string of a video access unit, if it carries what is
/// needed (SPS / sequence header).
pub fn video_codec_string(codec: Codec, au: &[u8]) -> Option<String> {
    match codec {
        Codec::H264 => {
            let (s, e) = nal_units(au).into_iter().find(|&(s, e)| e > s + 3 && au[s] & 0x1F == 7)?;
            let _ = e;
            Some(format!("avc1.{:02X}{:02X}{:02X}", au[s + 1], au[s + 2], au[s + 3]))
        }
        Codec::H265 => {
            let (s, e) = nal_units(au).into_iter().find(|&(s, e)| e > s + 2 && (au[s] >> 1) & 0x3F == 33)?;
            hevc_codec_string(&unescape_rbsp(&au[s..e]))
        }
        Codec::Av1 => av1_codec_string(au),
        Codec::Mpeg2Video => Some("mpeg2".into()),
        _ => None,
    }
}

/// `hev1.<space><profile>.<compat>.<tier><level>[.<constraint bytes>]`
/// from an SPS NAL unit (header included, RBSP unescaped).
fn hevc_codec_string(sps: &[u8]) -> Option<String> {
    // 2-byte NAL header, then vps_id(4) max_sub_layers_minus1(3) nesting(1),
    // then general profile_tier_level: 12 bytes
    let p = sps.get(3..15)?;
    let space = p[0] >> 6;
    let tier = (p[0] >> 5) & 1;
    let profile = p[0] & 0x1F;
    let compat = u32::from_be_bytes([p[1], p[2], p[3], p[4]]).reverse_bits();
    let level = p[11];
    let mut s = format!(
        "hev1.{}{}.{:X}.{}{}",
        ["", "A", "B", "C"][space as usize],
        profile,
        compat,
        if tier == 1 { 'H' } else { 'L' },
        level
    );
    let cons = &p[5..11];
    let n = cons.iter().rposition(|&b| b != 0).map(|i| i + 1).unwrap_or(0);
    for b in &cons[..n] {
        s += &format!(".{b:X}");
    }
    Some(s)
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let v = (*self.b.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn uvlc(&mut self) -> Option<u32> {
        let mut lz = 0;
        while self.bit()? == 0 {
            lz += 1;
            if lz >= 32 {
                return None;
            }
        }
        Some(self.bits(lz)? + ((1u64 << lz) - 1) as u32)
    }
}

fn leb128(b: &[u8]) -> Option<(usize, usize)> {
    let mut v = 0usize;
    for (i, &x) in b.iter().take(8).enumerate() {
        v |= ((x & 0x7F) as usize) << (7 * i);
        if x & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// `av01.<profile>.<level><tier>.<bitdepth>` from the sequence header OBU
/// of a temporal unit (low-overhead format).
fn av1_codec_string(tu: &[u8]) -> Option<String> {
    let mut b = tu;
    while let Some(&h) = b.first() {
        let typ = (h >> 3) & 15;
        let ext = h & 4 != 0;
        let hl = 1 + ext as usize;
        let (size, sl) = if h & 2 != 0 { leb128(b.get(hl..)?)? } else { (b.len() - hl, 0) };
        let body = b.get(hl + sl..hl + sl + size)?;
        if typ == 1 {
            return av1_seq_header(body);
        }
        b = &b[hl + sl + size..];
    }
    None
}

fn av1_seq_header(body: &[u8]) -> Option<String> {
    let mut r = Bits { b: body, pos: 0 };
    let profile = r.bits(3)?;
    let _still = r.bit()?;
    let reduced = r.bit()?;
    let (level, tier);
    if reduced == 1 {
        level = r.bits(5)?;
        tier = 0;
    } else {
        let timing = r.bit()?;
        let mut decoder_model = 0;
        let mut buffer_delay_len = 0;
        if timing == 1 {
            r.bits(32)?;
            r.bits(32)?;
            if r.bit()? == 1 {
                r.uvlc()?;
            }
            decoder_model = r.bit()?;
            if decoder_model == 1 {
                buffer_delay_len = r.bits(5)? + 1;
                r.bits(32)?;
                r.bits(5)?;
                r.bits(5)?;
            }
        }
        let initial_display_delay = r.bit()?;
        let ops = r.bits(5)? + 1;
        let (mut l0, mut t0) = (0, 0);
        for i in 0..ops {
            r.bits(12)?;
            let l = r.bits(5)?;
            let t = if l > 7 { r.bit()? } else { 0 };
            if decoder_model == 1 && r.bit()? == 1 {
                r.bits(buffer_delay_len)?;
                r.bits(buffer_delay_len)?;
                r.bit()?;
            }
            if initial_display_delay == 1 && r.bit()? == 1 {
                r.bits(4)?;
            }
            if i == 0 {
                (l0, t0) = (l, t);
            }
        }
        level = l0;
        tier = t0;
    }
    // frame size, tools, then color_config for the bit depth
    let wb = r.bits(4)? + 1;
    let hb = r.bits(4)? + 1;
    r.bits(wb)?;
    r.bits(hb)?;
    if reduced == 0 && r.bit()? == 1 {
        r.bits(4)?;
        r.bits(3)?;
    }
    r.bits(3)?; // 128x128 superblock, filter intra, intra edge filter
    if reduced == 0 {
        r.bits(4)?; // interintra, masked compound, warped motion, dual filter
        let order_hint = r.bit()?;
        if order_hint == 1 {
            r.bits(2)?;
        }
        let force_sct = if r.bit()? == 1 { 2 } else { r.bit()? };
        if force_sct > 0 && r.bit()? == 0 {
            r.bit()?;
        }
        if order_hint == 1 {
            r.bits(3)?;
        }
    }
    r.bits(3)?; // superres, cdef, restoration
    let high = r.bit()?;
    let depth = if profile == 2 && high == 1 {
        if r.bit()? == 1 {
            12
        } else {
            10
        }
    } else if high == 1 {
        10
    } else {
        8
    };
    Some(format!("av01.{profile}.{level:02}{}.{depth:02}", if tier == 1 { 'H' } else { 'M' }))
}

/// One audio frame in a PES payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub start: usize,
    pub end: usize,
    pub samples: u32,
}

/// Parameters found in the audio frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub codec_string: Option<String>,
}

const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// ADTS frames of a buffer.
pub fn split_adts(b: &[u8], info: &mut AudioInfo) -> Vec<AudioFrame> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 7 <= b.len() {
        if b[i] != 0xFF || b[i + 1] & 0xF6 != 0xF0 {
            i += 1;
            continue;
        }
        let len = ((b[i + 3] as usize & 3) << 11) | (b[i + 4] as usize) << 3 | (b[i + 5] as usize) >> 5;
        if len < 7 || i + len > b.len() {
            break;
        }
        let aot = (b[i + 2] >> 6) + 1;
        let sfi = ((b[i + 2] >> 2) & 15) as usize;
        let ch = ((b[i + 2] & 1) << 2) | (b[i + 3] >> 6);
        let blocks = (b[i + 6] & 3) as u32 + 1;
        if let Some(&sr) = AAC_RATES.get(sfi) {
            info.sample_rate = sr;
        }
        info.channels = ch as u16;
        info.codec_string = Some(format!("mp4a.40.{aot}"));
        out.push(AudioFrame { start: i, end: i + len, samples: 1024 * blocks });
        i += len;
    }
    out
}

const MPA_BR: [[u32; 15]; 5] = [
    [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448], // V1 L1
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],    // V1 L2
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],     // V1 L3
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],    // V2 L1
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],         // V2 L2/L3
];

/// MPEG audio frames (MPEG-1/2/2.5 layers I-III) of a buffer.
pub fn split_mpa(b: &[u8], info: &mut AudioInfo) -> Vec<AudioFrame> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= b.len() {
        if b[i] != 0xFF || b[i + 1] & 0xE0 != 0xE0 {
            i += 1;
            continue;
        }
        let ver = (b[i + 1] >> 3) & 3; // 3: MPEG-1, 2: MPEG-2, 0: 2.5
        let layer = 4 - ((b[i + 1] >> 1) & 3); // 1..3
        let bri = (b[i + 2] >> 4) as usize;
        let sri = ((b[i + 2] >> 2) & 3) as usize;
        let pad = ((b[i + 2] >> 1) & 1) as u32;
        if ver == 1 || layer == 4 || bri == 0 || bri == 15 || sri == 3 {
            i += 1;
            continue;
        }
        let sr = [44100, 48000, 32000][sri] >> match ver {
            3 => 0,
            2 => 1,
            _ => 2,
        };
        let v1 = ver == 3;
        let br = 1000
            * match (v1, layer) {
                (true, l) => MPA_BR[l as usize - 1][bri],
                (false, 1) => MPA_BR[3][bri],
                (false, _) => MPA_BR[4][bri],
            };
        let (len, samples) = match layer {
            1 => ((12 * br / sr + pad) * 4, 384),
            2 => (144 * br / sr + pad, 1152),
            _ if v1 => (144 * br / sr + pad, 1152),
            _ => (72 * br / sr + pad, 576),
        };
        let len = len as usize;
        if len < 4 || i + len > b.len() {
            break;
        }
        info.sample_rate = sr;
        info.channels = if (b[i + 3] >> 6) == 3 { 1 } else { 2 };
        info.codec_string = Some(match (layer, v1) {
            (3, _) => "mp3".into(),
            (_, true) => "mp4a.6B".into(),
            _ => "mp4a.69".into(),
        });
        out.push(AudioFrame { start: i, end: i + len, samples });
        i += len;
    }
    out
}

/// Samples (at 48 kHz) of an Opus packet from its TOC byte (RFC 6716 3.1).
pub fn opus_samples(p: &[u8]) -> u32 {
    let Some(&toc) = p.first() else { return 0 };
    let cfg = toc >> 3;
    // frame duration in units of 2.5 ms (120 samples)
    let units = match cfg {
        0..=11 => [4, 8, 16, 24][cfg as usize % 4],
        12..=15 => [4, 8][cfg as usize % 2],
        _ => [1, 2, 4, 8][cfg as usize % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => p.get(1).map(|c| (c & 0x3F) as u32).unwrap_or(0),
    };
    units * 120 * frames
}

/// Opus access units of a PES payload in TS (opus_control_header +
/// payload each); the returned ranges are the Opus packets only.
pub fn split_opus(b: &[u8], info: &mut AudioInfo) -> Vec<AudioFrame> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= b.len() {
        if b[i] != 0x7F || b[i + 1] & 0xE0 != 0xE0 {
            break;
        }
        let (start_trim, end_trim, ext) = (b[i + 1] & 0x10 != 0, b[i + 1] & 0x08 != 0, b[i + 1] & 0x04 != 0);
        let mut j = i + 2;
        let mut size = 0usize;
        loop {
            let Some(&x) = b.get(j) else { return out };
            j += 1;
            size += x as usize;
            if x != 0xFF {
                break;
            }
        }
        j += 2 * start_trim as usize + 2 * end_trim as usize;
        if ext {
            let Some(&l) = b.get(j) else { return out };
            j += 1 + l as usize;
        }
        if j + size > b.len() {
            break;
        }
        let pkt = &b[j..j + size];
        info.sample_rate = 48000;
        if info.channels == 0 {
            info.channels = if pkt.first().is_some_and(|t| t & 4 != 0) { 2 } else { 1 };
        }
        info.codec_string = Some("opus".into());
        out.push(AudioFrame { start: j, end: j + size, samples: opus_samples(pkt) });
        i = j + size;
    }
    out
}

/// Channels from the PMT descriptors of an Opus stream (DVB extension
/// descriptor 0x7F, tag 0x80, channel_config_code), if present.
pub fn opus_channels(desc: &[u8]) -> Option<u16> {
    let mut d = desc;
    while d.len() >= 2 {
        let (tag, len) = (d[0], d[1] as usize);
        let body = d.get(2..2 + len)?;
        if tag == 0x7F && len >= 2 && body[0] == 0x80 {
            let c = body[1];
            return Some(if c <= 8 { c.max(1) as u16 } else { 2 });
        }
        d = &d[2 + len..];
    }
    None
}

/// Split one audio PES payload into frames (whole payload for codecs that
/// are not split).
pub fn split_audio(codec: Codec, b: &[u8], info: &mut AudioInfo) -> Vec<AudioFrame> {
    let v = match codec {
        Codec::Aac => split_adts(b, info),
        Codec::MpegAudio => split_mpa(b, info),
        Codec::Opus => split_opus(b, info),
        _ => vec![],
    };
    if v.is_empty() && !b.is_empty() && !matches!(codec, Codec::Aac | Codec::MpegAudio | Codec::Opus) {
        return vec![AudioFrame { start: 0, end: b.len(), samples: 0 }];
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_string() {
        let au = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0xAC, 0, 0, 1, 0x68, 0xEE];
        assert_eq!(video_codec_string(Codec::H264, &au).unwrap(), "avc1.64001F");
        assert!(video_codec_string(Codec::H264, &[0, 0, 1, 0x65, 1]).is_none());
    }

    #[test]
    fn hevc_string() {
        // Main profile, compat 0x60000000, constraint 0x90 0..., level 93 (3.1)
        let mut sps = vec![0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0, 0, 0, 0, 0, 93, 0xA0];
        assert_eq!(video_codec_string(Codec::H265, &sps).unwrap(), "hev1.1.6.L93.90");
        // with an emulation prevention byte in the constraint flags
        sps = vec![0, 0, 1, 0x42, 0x01, 0x01, 0x21, 0x60, 0x00, 0x00, 0x03, 0x00, 0xB0, 0, 0, 0, 0, 0, 120];
        assert_eq!(video_codec_string(Codec::H265, &sps).unwrap(), "hev1.1.6.H120.B0");
    }

    #[test]
    fn adts_and_mpa() {
        // two ADTS frames, 48 kHz (sfi 3) stereo, AAC LC, 10 bytes each
        let mut b = vec![];
        for _ in 0..2 {
            let len = 10usize;
            b.extend_from_slice(&[0xFF, 0xF1, 0x40 | (3 << 2), 0x80 | (len >> 11) as u8, (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC, 1, 2, 3]);
        }
        let mut info = AudioInfo::default();
        let f = split_adts(&b, &mut info);
        assert_eq!(f.len(), 2);
        assert_eq!((f[1].start, f[1].end, f[1].samples), (10, 20, 1024));
        assert_eq!((info.sample_rate, info.channels, info.codec_string.as_deref()), (48000, 2, Some("mp4a.40.2")));
        // MPEG-1 layer II, 192 kbit/s, 48 kHz: 576 bytes
        let mut m = vec![0u8; 576 * 2];
        for k in 0..2 {
            m[k * 576..k * 576 + 4].copy_from_slice(&[0xFF, 0xFD, 0xA4, 0x04]);
        }
        let mut info = AudioInfo::default();
        let f = split_mpa(&m, &mut info);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].end, 576);
        assert_eq!(f[0].samples, 1152);
        assert_eq!(info.codec_string.as_deref(), Some("mp4a.6B"));
    }

    #[test]
    fn opus() {
        // TOC config 31 (CELT 20 ms), stereo, 1 frame
        let pkt = [0xFC, 1, 2, 3];
        assert_eq!(opus_samples(&pkt), 960);
        let mut b = vec![0x7F, 0xE0, 4];
        b.extend_from_slice(&pkt);
        b.extend_from_slice(&[0x7F, 0xF0, 4, 0, 0]); // start trim
        b.extend_from_slice(&pkt);
        let mut info = AudioInfo::default();
        let f = split_opus(&b, &mut info);
        assert_eq!(f.len(), 2);
        assert_eq!(&b[f[1].start..f[1].end], &pkt);
        assert_eq!(info.channels, 2);
        assert_eq!(opus_channels(&[0x05, 4, b'O', b'p', b'u', b's', 0x7F, 2, 0x80, 1]), Some(1));
    }
}
