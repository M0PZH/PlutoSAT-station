// Binary WebSocket messages of plutosatd protocol v1 (docs/api.md, section 3.4).
//
// Every message starts with a common header; the payload starts at the
// header length H the message states (later versions may append fields, so
// H is read, never assumed). All values are little-endian. Pure functions:
// no DOM, usable in workers and in node tests.

export const KIND = Object.freeze({ VIDEO: 1, AUDIO: 2, CONSTELLATION: 3, SPECTRUM: 4, NB_AUDIO: 5, NB_METER: 6 });
export const FLAG = Object.freeze({ KEY: 1, DISCONTINUITY: 2, TIMING_LOOP: 4 });
export const SPECTRUM_FORMAT = Object.freeze({ F32: 1, U8: 2 });

const COMMON = 24;                       // bytes up to and including the i64 timestamp
const MIN_HEADER = { 1: 32, 2: 32, 3: 24, 4: 56, 5: 48, 6: 48 };

/** Spectrum source ids (kind 4, api.md 3.4): 0 = rx0, 1 = rx1, 16 + c = nbiq channel c: a user's NB zoom (channels 0..3, 5..7), 20 = the NB overview (channel 4). */
export const SPECTRUM_SOURCE = Object.freeze({ RX0: 0, RX1: 1, NB_ZOOM0: 16, NB_OVERVIEW: 20 });
/** Which store event a spectrum frame belongs to: 'spectrum' (wideband), 'nb.spectrum' (overview) or 'nb.zoom'. */
export function spectrumStream(source) {
  if (source === SPECTRUM_SOURCE.NB_OVERVIEW) return 'nb.spectrum';
  if (source >= 16 && source < 24) return 'nb.zoom';
  return 'spectrum';
}

/** i64 to a Number; -1 (and anything negative) = none. PTS values are 33-bit, server times < 2^53 µs. */
function i64(dv, off) {
  const v = dv.getBigInt64(off, true);
  return v < 0n ? null : Number(v);
}

/** A typed view on a payload; copies when the offset is not aligned for the element size. */
function typed(Ctor, buf, off, count) {
  const bytes = count * Ctor.BYTES_PER_ELEMENT;
  if ((buf.byteOffset + off) % Ctor.BYTES_PER_ELEMENT === 0) return new Ctor(buf.buffer, buf.byteOffset + off, count);
  return new Ctor(buf.buffer.slice(buf.byteOffset + off, buf.byteOffset + off + bytes));
}

export class FrameError extends Error {}

/**
 * Parse one binary message.
 * @param {ArrayBuffer|Uint8Array} data
 * @returns {object} { version, kind, source, flags, key, discontinuity, headerLength, seq, ... }
 *   kinds 1/2: codec, pts (90 kHz or null), pcr (90 kHz or null), pid, payload (Uint8Array, a view),
 *           recvUs (daemon monotonic µs or null), epoch (timeline epoch, protocol 1.1; null before)
 *   kind 1: dts (null = same as pts)
 *   kind 2: sampleRate, channels, samples (0 = unknown)
 *   kind 3: format, count, time (µs), timingLoop, iq (Int16Array, interleaved I/Q)
 *   kind 4: format, bins, time, centreHz, binHz, offsetDb, stepDb, navg, unit, simulated,
 *           overflow, saturated, db (Float32Array of dB values, lowest frequency first)
 *   kind 5: channel, gap, format, samples, counter (12 kHz sample index), sampleRate, channels,
 *           recvUs, session, pcm (Int16Array)
 *   kind 6: channel, session, counter, levelDb, peakDb, channelDb, agcDb (dB / dBFS), monoUs
 *   unknown kinds: { kind, unknown: true } (clients ignore them)
 * @throws {FrameError} on a malformed message
 */
export function parseFrame(data) {
  const buf = data instanceof Uint8Array ? data : new Uint8Array(data);
  if (buf.byteLength < COMMON) throw new FrameError(`message too short (${buf.byteLength} bytes)`);
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const version = dv.getUint8(0);
  if (version !== 1) throw new FrameError(`unsupported binary version ${version}`);
  const kind = dv.getUint8(1);
  const H = dv.getUint16(4, true);
  if (H < COMMON || H > buf.byteLength) throw new FrameError(`bad header length ${H} (message ${buf.byteLength} bytes)`);
  const flags = dv.getUint8(3);
  const f = {
    version,
    kind,
    source: dv.getUint8(2),
    flags,
    key: !!(flags & FLAG.KEY),
    discontinuity: !!(flags & FLAG.DISCONTINUITY),
    headerLength: H,
    seq: dv.getUint32(8, true),
  };
  const min = MIN_HEADER[kind];
  if (!min) return { ...f, unknown: true };
  if (H < min) throw new FrameError(`kind ${kind}: header length ${H} < ${min}`);
  const payloadLen = buf.byteLength - H;

  switch (kind) {
    case KIND.VIDEO:
    case KIND.AUDIO: {
      f.codec = dv.getUint16(6, true);
      f.pid = dv.getUint32(12, true);
      f.pts = i64(dv, 16);
      f.payload = buf.subarray(H);
      // protocol v1 draft 2: PCR (90 kHz, -1 = none) at offset 32 of both media kinds
      f.pcr = H >= 40 ? i64(dv, 32) : null;
      // daemon receive time (CLOCK_MONOTONIC µs, /api/info clock.mono_us), when the header carries it
      f.recvUs = H >= 48 ? i64(dv, 40) : null;
      // protocol 1.1: timeline epoch (a new timeline: reset both streams; the
      // discontinuity flag with the same epoch only means dropped data)
      f.epoch = H >= 56 ? dv.getUint32(48, true) : null;
      if (kind === KIND.VIDEO) {
        f.dts = i64(dv, 24);
      } else {
        f.sampleRate = dv.getUint32(24, true);
        f.channels = dv.getUint16(28, true);
        f.samples = dv.getUint16(30, true);
      }
      return f;
    }
    case KIND.CONSTELLATION: {
      f.format = dv.getUint16(6, true);
      f.count = dv.getUint32(12, true);
      f.time = i64(dv, 16);
      f.timingLoop = !!(flags & FLAG.TIMING_LOOP);
      if (f.format !== 1) throw new FrameError(`constellation: unknown format ${f.format}`);
      const n = Math.min(f.count, Math.floor(payloadLen / 4));
      f.count = n;
      f.iq = typed(Int16Array, buf, H, n * 2);
      return f;
    }
    case KIND.SPECTRUM: {
      f.format = dv.getUint16(6, true);
      f.bins = dv.getUint32(12, true);
      f.time = i64(dv, 16);
      f.centreHz = dv.getFloat64(24, true);
      f.binHz = dv.getFloat64(32, true);
      f.offsetDb = dv.getFloat32(40, true);
      f.stepDb = dv.getFloat32(44, true);
      f.navg = dv.getUint16(48, true);
      f.unit = dv.getUint8(50);
      const sf = dv.getUint8(51);
      f.simulated = !!(sf & 1);
      f.overflow = !!(sf & 2);
      f.saturated = !!(sf & 4);
      const n = f.bins;
      if (f.format === SPECTRUM_FORMAT.F32) {
        if (payloadLen < n * 4) throw new FrameError(`spectrum: ${n} f32 bins need ${n * 4} bytes, have ${payloadLen}`);
        f.db = typed(Float32Array, buf, H, n);
      } else if (f.format === SPECTRUM_FORMAT.U8) {
        if (payloadLen < n) throw new FrameError(`spectrum: ${n} u8 bins need ${n} bytes, have ${payloadLen}`);
        const db = new Float32Array(n);
        const off = f.offsetDb, step = f.stepDb;
        for (let i = 0; i < n; i++) db[i] = off + buf[H + i] * step;
        f.db = db;
      } else {
        throw new FrameError(`spectrum: unknown format ${f.format}`);
      }
      return f;
    }
    case KIND.NB_AUDIO: {
      f.channel = f.source;
      f.nbGap = !!(flags & FLAG.DISCONTINUITY);
      f.format = dv.getUint16(6, true);
      if (f.format !== 1) throw new FrameError(`nb audio: unknown format ${f.format}`);
      f.counter = i64(dv, 16) ?? 0;
      f.sampleRate = dv.getUint32(24, true) || 12000;
      f.channels = dv.getUint16(28, true) || 1;
      f.recvUs = i64(dv, 32);
      f.session = dv.getUint32(40, true);
      const n = Math.min(dv.getUint32(12, true), Math.floor(payloadLen / 2));
      f.samples = n;
      f.pcm = typed(Int16Array, buf, H, n);
      return f;
    }
    case KIND.NB_METER: {
      f.channel = f.source;
      f.session = dv.getUint32(12, true);
      f.counter = i64(dv, 16) ?? 0;
      f.levelDb = dv.getFloat32(24, true);
      f.peakDb = dv.getFloat32(28, true);
      f.channelDb = dv.getFloat32(32, true);
      f.agcDb = dv.getFloat32(36, true);
      f.monoUs = i64(dv, 40);
      return f;
    }
    default:
      return { ...f, unknown: true };
  }
}

/**
 * The frequency range a spectrum frame covers, edge to edge: bin k is centred
 * at centre + (k - N/2) x binHz, so bin 0's lower edge is half a bin below.
 * `shiftHz` maps the IF to another frequency plan (e.g. + LNB LO).
 */
export function spectrumRange(f, shiftHz = 0) {
  const startHz = f.centreHz + shiftHz - (f.bins / 2 + 0.5) * f.binHz;
  return { startHz, spanHz: f.bins * f.binHz };
}

/**
 * The spectrum `bins` option to ask for (api.md 3.2: 512 .. 4096, powers
 * of two): what the view needs, at most the source's transform length
 * (`GET /api/spectrum` / `nb.config` `bins`; 512..4096 since protocol 1.3,
 * unknown: 4096). The server sends min(requested, N) bins anyway; the
 * frames always carry their own count, which is what the views use.
 */
export function requestBins(want, sourceBins) {
  const n = sourceBins >= 512 && sourceBins <= 4096 ? sourceBins : 4096;
  let b = 512;
  while (b < want && b < n) b *= 2;
  return Math.min(b, n);
}

/**
 * Per-stream sequence tracking. `check(f)` returns the number of messages
 * missed before f (0 = none) and remembers f.seq. The first message of a
 * stream (or after reset) never counts as a gap.
 */
export class SeqTracker {
  constructor() { this.last = new Map(); }
  static key(f) { return `${f.kind}:${f.source}`; }
  check(f) {
    const k = SeqTracker.key(f);
    const prev = this.last.get(k);
    this.last.set(k, f.seq);
    if (prev === undefined) return 0;
    const gap = (f.seq - prev - 1) >>> 0;     // u32 wrap
    return gap > 0x7fffffff ? 0 : gap;        // a step backwards (server restart): not a gap
  }
  reset(kind, source) {
    if (kind == null) this.last.clear();
    else this.last.delete(`${kind}:${source}`);
  }
}

/** Build a binary message (for tests and the mock server). */
export function buildFrame({ kind, source = 0, flags = 0, codec = 0, format, seq = 0, pid = 0, count, pts = -1, dts = -1, time = 0,
  sampleRate = 0, channels = 0, samples = 0, centreHz = 0, binHz = 0, offsetDb = 0, stepDb = 1, navg = 1, unit = 0,
  specFlags = 0, pcr = -1, recvUs, epoch, headerLength, payload = new Uint8Array(0),
  counter = 0, session = 0, levelDb = 0, peakDb = 0, channelDb = 0, agcDb = 0 }) {
  const min = MIN_HEADER[kind] ?? COMMON;
  const H = headerLength ?? (kind === KIND.VIDEO || kind === KIND.AUDIO ? (epoch != null ? 56 : 40) : min);
  const p = payload instanceof Uint8Array ? payload : new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength);
  const out = new Uint8Array(H + p.byteLength);
  const dv = new DataView(out.buffer);
  dv.setUint8(0, 1);
  dv.setUint8(1, kind);
  dv.setUint8(2, source);
  dv.setUint8(3, flags);
  dv.setUint16(4, H, true);
  dv.setUint32(8, seq >>> 0, true);
  if (kind === KIND.VIDEO || kind === KIND.AUDIO) {
    dv.setUint16(6, codec, true);
    dv.setUint32(12, pid, true);
    dv.setBigInt64(16, BigInt(pts ?? -1), true);
    if (kind === KIND.VIDEO) dv.setBigInt64(24, BigInt(dts ?? -1), true);
    else { dv.setUint32(24, sampleRate, true); dv.setUint16(28, channels, true); dv.setUint16(30, samples, true); }
    if (H >= 40) dv.setBigInt64(32, BigInt(pcr ?? -1), true);
    if (H >= 48) dv.setBigInt64(40, BigInt(recvUs ?? -1), true);
    if (H >= 56) dv.setUint32(48, (epoch ?? 0) >>> 0, true);
  } else if (kind === KIND.NB_AUDIO) {
    dv.setUint16(6, format ?? 1, true);
    dv.setUint32(12, count ?? p.byteLength / 2, true);
    dv.setBigInt64(16, BigInt(counter), true);
    dv.setUint32(24, sampleRate || 12000, true);
    dv.setUint16(28, channels || 1, true);
    dv.setBigInt64(32, BigInt(recvUs ?? -1), true);
    dv.setUint32(40, session, true);
  } else if (kind === KIND.NB_METER) {
    dv.setUint32(12, session, true);
    dv.setBigInt64(16, BigInt(counter), true);
    dv.setFloat32(24, levelDb, true);
    dv.setFloat32(28, peakDb, true);
    dv.setFloat32(32, channelDb, true);
    dv.setFloat32(36, agcDb, true);
    dv.setBigInt64(40, BigInt(recvUs ?? -1), true);
  } else if (kind === KIND.CONSTELLATION) {
    dv.setUint16(6, format ?? 1, true);
    dv.setUint32(12, count ?? p.byteLength / 4, true);
    dv.setBigInt64(16, BigInt(Math.round(time)), true);
  } else if (kind === KIND.SPECTRUM) {
    dv.setUint16(6, format ?? 1, true);
    dv.setUint32(12, count ?? (format === 2 ? p.byteLength : p.byteLength / 4), true);
    dv.setBigInt64(16, BigInt(Math.round(time)), true);
    dv.setFloat64(24, centreHz, true);
    dv.setFloat64(32, binHz, true);
    dv.setFloat32(40, offsetDb, true);
    dv.setFloat32(44, stepDb, true);
    dv.setUint16(48, navg, true);
    dv.setUint8(50, unit);
    dv.setUint8(51, specFlags);
  }
  out.set(p, H);
  return out;
}
