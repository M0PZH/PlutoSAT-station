// Codec ids of protocol v1 and bitstream helpers: WebCodecs codec strings
// from parameter sets, ADTS / MPEG audio / Opus frame headers, key frame and
// non-reference frame detection. Pure functions over Uint8Array; the mock
// server uses them too.

export const CODEC = Object.freeze({
  UNKNOWN: 0, H264: 1, H265: 2, AV1: 3, MPEG2V: 4,
  AAC: 16, AAC_LATM: 17, MPEG_AUDIO: 18, OPUS: 19, AC3: 20,
});

export const CODEC_NAMES = {
  0: 'unknown', 1: 'H.264', 2: 'H.265', 3: 'AV1', 4: 'MPEG-2 video',
  16: 'AAC', 17: 'AAC LATM', 18: 'MPEG audio', 19: 'Opus', 20: 'AC-3',
};

/** api.md `codec` names ("h264", "aac") to ids. */
export const CODEC_BY_NAME = {
  h264: 1, h265: 2, hevc: 2, av1: 3, mpeg2: 4, mpeg2video: 4,
  aac: 16, aac_latm: 17, latm: 17, mp2: 18, mp3: 18, mpeg_audio: 18, mpa: 18, opus: 19, ac3: 20,
};

export const codecName = (id) => CODEC_NAMES[id] ?? `codec ${id}`;

const hex2 = (v) => v.toString(16).toUpperCase().padStart(2, '0');

// ---------------------------------------------------------------- Annex B

/** NAL units of an Annex B byte stream: [{type, start, end}] (start = the NAL header byte). */
export function annexBNals(buf, hevc = false) {
  const marks = [];
  const n = buf.length;
  let i = 0;
  while (i + 2 < n) {
    if (buf[i] === 0 && buf[i + 1] === 0 && buf[i + 2] === 1) { marks.push(i + 3); i += 3; } else i++;
  }
  const nals = [];
  for (let k = 0; k < marks.length; k++) {
    const s = marks[k];
    let e = k + 1 < marks.length ? marks[k + 1] - 3 : n;
    while (e > s && buf[e - 1] === 0) e--;        // the extra zero of a 4-byte start code
    if (e <= s) continue;
    const type = hevc ? (buf[s] >> 1) & 0x3f : buf[s] & 0x1f;
    nals.push({ type, start: s, end: e });
  }
  return nals;
}

/** Remove emulation prevention bytes (00 00 03 -> 00 00). */
export function unescapeRbsp(buf, start = 0, end = buf.length) {
  const out = new Uint8Array(end - start);
  let o = 0, zeros = 0;
  for (let i = start; i < end; i++) {
    const b = buf[i];
    if (zeros >= 2 && b === 3) { zeros = 0; continue; }
    zeros = b === 0 ? zeros + 1 : 0;
    out[o++] = b;
  }
  return out.subarray(0, o);
}

/** `avc1.PPCCLL` from the first SPS in an H.264 access unit, or null. */
export function h264CodecString(au) {
  for (const nal of annexBNals(au)) {
    if (nal.type === 7 && nal.end - nal.start >= 4) {
      return `avc1.${hex2(au[nal.start + 1])}${hex2(au[nal.start + 2])}${hex2(au[nal.start + 3])}`;
    }
  }
  return null;
}

function reverseBits32(v) {
  let r = 0;
  for (let i = 0; i < 32; i++) { r = (r << 1) | (v & 1); v >>>= 1; }
  return r >>> 0;
}

/** `hev1.P.C.TL.B` (ISO/IEC 14496-15 annex E) from the first SPS in an H.265 access unit, or null. */
export function h265CodecString(au) {
  for (const nal of annexBNals(au, true)) {
    if (nal.type !== 33) continue;
    const r = unescapeRbsp(au, nal.start, Math.min(nal.end, nal.start + 40));
    if (r.length < 15) return null;
    // r[0..1] NAL header; r[2]: vps id(4) max_sub_layers_minus1(3) nesting(1); then profile_tier_level
    const p = r[3];
    const space = p >> 6, tier = (p >> 5) & 1, profile = p & 0x1f;
    const compat = ((r[4] << 24) | (r[5] << 16) | (r[6] << 8) | r[7]) >>> 0;
    const cons = [...r.subarray(8, 14)];
    while (cons.length && cons[cons.length - 1] === 0) cons.pop();
    const parts = ['hev1', `${['', 'A', 'B', 'C'][space]}${profile}`, reverseBits32(compat).toString(16).toUpperCase(),
      `${tier ? 'H' : 'L'}${r[14]}`, ...cons.map((b) => b.toString(16).toUpperCase())];
    return parts.join('.');
  }
  return null;
}

// ---------------------------------------------------------------- AV1

function leb128(buf, i) {
  let v = 0, n = 0;
  for (let k = 0; k < 8 && i + k < buf.length; k++) {
    const b = buf[i + k];
    v += (b & 0x7f) * 2 ** (7 * k);
    n++;
    if (!(b & 0x80)) break;
  }
  return [v, n];
}

/** OBUs of a low-overhead AV1 temporal unit: [{type, start, end}] (payload bounds). */
export function av1Obus(buf) {
  const out = [];
  let i = 0;
  while (i < buf.length) {
    const h = buf[i];
    const type = (h >> 3) & 0xf, ext = (h >> 2) & 1, hasSize = (h >> 1) & 1;
    let p = i + 1 + ext;
    let size;
    if (hasSize) { const [v, n] = leb128(buf, p); size = v; p += n; } else size = buf.length - p;
    if (p + size > buf.length) break;
    out.push({ type, start: p, end: p + size });
    i = p + size;
  }
  return out;
}

class Bits {
  constructor(buf, start = 0) { this.buf = buf; this.pos = start * 8; }
  u(n) {
    let v = 0;
    for (let k = 0; k < n; k++) {
      const byte = this.buf[this.pos >> 3] ?? 0;
      v = v * 2 + ((byte >> (7 - (this.pos & 7))) & 1);
      this.pos++;
    }
    return v;
  }
}

/** `av01.P.LLT.DD` from a sequence header OBU in a temporal unit, or null. */
export function av1CodecString(tu) {
  for (const o of av1Obus(tu)) {
    if (o.type !== 1) continue;
    const b = new Bits(tu, o.start);
    const profile = b.u(3);
    b.u(1);                              // still_picture
    const reduced = b.u(1);
    let level = 0, tier = 0;
    if (reduced) level = b.u(5);
    else {
      if (b.u(1)) return `av01.${profile}.08M.08`;   // timing_info present: rare in DATV, keep a generic level
      b.u(1);                            // initial_display_delay_present_flag
      b.u(5);                            // operating_points_cnt_minus_1
      b.u(12);                           // operating_point_idc[0]
      level = b.u(5);
      if (level > 7) tier = b.u(1);
    }
    return `av01.${profile}.${String(level).padStart(2, '0')}${tier ? 'H' : 'M'}.08`;
  }
  return null;
}

/** Codec string for a key frame, derived from its parameter sets; null if they are missing. */
export function videoCodecString(codecId, au) {
  if (codecId === CODEC.H264) return h264CodecString(au);
  if (codecId === CODEC.H265) return h265CodecString(au);
  if (codecId === CODEC.AV1) return av1CodecString(au);
  return null;
}

/** Fallback codec strings when neither the server nor the bitstream gives one. */
export const GENERIC_VIDEO_CODEC = { 1: 'avc1.64001F', 2: 'hev1.1.6.L93.B0', 3: 'av01.0.08M.08' };

/** Whether an access unit is a random access point. */
export function isKeyFrame(codecId, au) {
  if (codecId === CODEC.H264) return annexBNals(au).some((n) => n.type === 5);
  if (codecId === CODEC.H265) return annexBNals(au, true).some((n) => n.type >= 16 && n.type <= 21);
  if (codecId === CODEC.AV1) {
    for (const o of av1Obus(au)) {
      if (o.type === 3 || o.type === 6) {
        const b = au[o.start] ?? 0;
        return !(b & 0x80) && ((b >> 5) & 3) === 0;   // show_existing_frame = 0, frame_type = KEY_FRAME
      }
    }
  }
  return false;
}

/**
 * Whether no other picture references this access unit, so a decoder that
 * falls behind may skip it: H.264 nal_ref_idc = 0, H.265 sub-layer
 * non-reference pictures (TRAIL_N, TSA_N, STSA_N, RADL_N, RASL_N). AV1 and
 * unknown codecs: false (cannot tell cheaply).
 */
export function isDisposable(codecId, au) {
  if (codecId === CODEC.H264) {
    const vcl = annexBNals(au).filter((n) => n.type >= 1 && n.type <= 5);
    return vcl.length > 0 && vcl.every((n) => (au[n.start] & 0x60) === 0);
  }
  if (codecId === CODEC.H265) {
    const vcl = annexBNals(au, true).filter((n) => n.type <= 31);
    return vcl.length > 0 && vcl.every((n) => n.type <= 14 && n.type % 2 === 0);
  }
  return false;
}

// ---------------------------------------------------------------- AAC ADTS

export const AAC_RATES = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/** ADTS header at `i`: { headerLength, frameLength, objectType, sampleRate, channels, samples, rateIndex } or null. */
export function parseAdts(buf, i = 0) {
  if (buf.length < i + 7 || buf[i] !== 0xff || (buf[i + 1] & 0xf6) !== 0xf0) return null;
  const protectionAbsent = buf[i + 1] & 1;
  const objectType = (buf[i + 2] >> 6) + 1;
  const rateIndex = (buf[i + 2] >> 2) & 0xf;
  const channels = ((buf[i + 2] & 1) << 2) | (buf[i + 3] >> 6);
  const frameLength = ((buf[i + 3] & 3) << 11) | (buf[i + 4] << 3) | (buf[i + 5] >> 5);
  const blocks = (buf[i + 6] & 3) + 1;
  const headerLength = protectionAbsent ? 7 : 9;
  if (frameLength < headerLength || rateIndex >= AAC_RATES.length) return null;
  return { headerLength, frameLength, objectType, rateIndex, sampleRate: AAC_RATES[rateIndex], channels, samples: 1024 * blocks };
}

/** AudioSpecificConfig (2 bytes) for an ADTS header: a WebCodecs `description` for mp4a.40.x. */
export function adtsToAsc(h) {
  return new Uint8Array([(h.objectType << 3) | (h.rateIndex >> 1), ((h.rateIndex & 1) << 7) | (h.channels << 3)]);
}

// ---------------------------------------------------------------- MPEG audio

const MPA_BITRATES = {
  v1: { 1: [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        2: [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        3: [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320] },
  v2: { 1: [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        2: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        3: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160] },
};
const MPA_RATES = { 3: [44100, 48000, 32000], 2: [22050, 24000, 16000], 0: [11025, 12000, 8000] };

/** MPEG audio frame header at `i`: { layer, version, sampleRate, channels, bitrate, frameLength, samples } or null. */
export function parseMpegAudio(buf, i = 0) {
  if (buf.length < i + 4 || buf[i] !== 0xff || (buf[i + 1] & 0xe0) !== 0xe0) return null;
  const ver = (buf[i + 1] >> 3) & 3;          // 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5
  const layer = 4 - ((buf[i + 1] >> 1) & 3);  // 1..3
  const brIdx = buf[i + 2] >> 4, srIdx = (buf[i + 2] >> 2) & 3, pad = (buf[i + 2] >> 1) & 1;
  if (ver === 1 || layer === 4 || brIdx === 0 || brIdx === 15 || srIdx === 3) return null;
  const bitrate = MPA_BITRATES[ver === 3 ? 'v1' : 'v2'][layer][brIdx] * 1000;
  const sampleRate = MPA_RATES[ver][srIdx];
  const channels = (buf[i + 3] >> 6) === 3 ? 1 : 2;
  let samples, frameLength;
  if (layer === 1) { samples = 384; frameLength = (Math.floor((12 * bitrate) / sampleRate) + pad) * 4; }
  else if (layer === 2 || ver === 3) { samples = 1152; frameLength = Math.floor((144 * bitrate) / sampleRate) + pad; }
  else { samples = 576; frameLength = Math.floor((72 * bitrate) / sampleRate) + pad; }
  return { layer, version: ver === 3 ? 1 : ver === 2 ? 2 : 2.5, sampleRate, channels, bitrate, frameLength, samples };
}

// ---------------------------------------------------------------- Opus

/** Samples (at 48 kHz) in an Opus packet, from its TOC byte (RFC 6716, 3.1). */
export function opusSamples(pkt) {
  if (!pkt.length) return 0;
  const toc = pkt[0], cfg = toc >> 3, code = toc & 3;
  let fs;   // samples per frame: SILK 10/20/40/60 ms, hybrid 10/20 ms, CELT 2.5/5/10/20 ms
  if (cfg < 12) fs = [480, 960, 1920, 2880][cfg & 3];
  else if (cfg < 16) fs = [480, 960][cfg & 1];
  else fs = [120, 240, 480, 960][cfg & 3];
  const frames = code === 0 ? 1 : code < 3 ? 2 : (pkt[1] ?? 0) & 0x3f;
  return fs * frames;
}

/** Split an Opus-in-TS PES payload (ETSI TS 102 366 control headers) into packets: [{ data, trimStart, trimEnd }]. */
export function splitOpusTs(buf) {
  const out = [];
  let i = 0;
  while (i + 2 <= buf.length) {
    if (buf[i] !== 0x7f || (buf[i + 1] & 0xe0) !== 0xe0) break;
    const flags = buf[i + 1];
    i += 2;
    let size = 0;
    while (i < buf.length) { const b = buf[i++]; size += b; if (b !== 0xff) break; }
    let trimStart = 0, trimEnd = 0;
    if (flags & 0x10) { trimStart = ((buf[i] << 8) | buf[i + 1]) & 0x1fff; i += 2; }
    if (flags & 0x08) { trimEnd = ((buf[i] << 8) | buf[i + 1]) & 0x1fff; i += 2; }
    if (flags & 0x04) { const n = buf[i]; i += 1 + n; }
    if (i + size > buf.length) break;
    out.push({ data: buf.subarray(i, i + size), trimStart, trimEnd });
    i += size;
  }
  return out;
}
