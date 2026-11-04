// plutosat-ft8: loader and wrapper for the WebAssembly build (no
// wasm-bindgen; the module exports a plain C API, see src/ffi.rs).
//
//   import { loadFt8 } from './ft8.js';
//   const ft8 = await loadFt8('plutosat_ft8.wasm');
//   const dec = ft8.decoder('FT8');
//   const results = dec.decode(float32Samples, 48000, slotUnixSeconds);
//
// Works in a window, a Worker and in Node (pass the bytes instead of a URL).
// The module imports nothing; all memory is its own linear memory.

const enc = new TextEncoder();
const dec = new TextDecoder();

export async function loadFt8(source) {
  let instance;
  if (source instanceof ArrayBuffer || ArrayBuffer.isView(source)) {
    ({ instance } = await WebAssembly.instantiate(source, {}));
  } else if (typeof WebAssembly.instantiateStreaming === 'function') {
    try {
      ({ instance } = await WebAssembly.instantiateStreaming(fetch(source), {}));
    } catch (e) {
      // servers without application/wasm: fall back to an ArrayBuffer
      const bytes = await (await fetch(source)).arrayBuffer();
      ({ instance } = await WebAssembly.instantiate(bytes, {}));
    }
  } else {
    const bytes = await (await fetch(source)).arrayBuffer();
    ({ instance } = await WebAssembly.instantiate(bytes, {}));
  }
  return new Ft8Module(instance.exports);
}

export class Ft8Module {
  constructor(exports) {
    this.x = exports;
  }

  // Views must be re-created after every call: the memory may grow.
  get u8() {
    return new Uint8Array(this.x.memory.buffer);
  }

  readCString(ptr) {
    const m = this.u8;
    let end = ptr;
    while (m[end] !== 0) end++;
    return dec.decode(m.subarray(ptr, end));
  }

  // Copies a Float32Array into wasm memory; returns [ptr, bytes].
  putF32(samples) {
    const bytes = samples.length * 4;
    const ptr = this.x.ft8_alloc(bytes);
    new Float32Array(this.x.memory.buffer, ptr, samples.length).set(samples);
    return [ptr, bytes];
  }

  putString(s) {
    const b = enc.encode(s);
    const ptr = this.x.ft8_alloc(Math.max(1, b.length));
    this.u8.set(b, ptr);
    return [ptr, b.length];
  }

  decoder(mode = 'FT8') {
    return new Ft8Decoder(this, String(mode).toUpperCase() === 'FT4' ? 1 : 0);
  }
}

export class Ft8Decoder {
  constructor(mod, modeCode) {
    this.m = mod;
    this.h = mod.x.ft8_decoder_new(modeCode);
    const info = mod.x.ft8_mode(this.h);
    this.mode = info & 1 ? 'FT4' : 'FT8';
    this.slotSeconds = (info >>> 1) / 1000; // 15 or 7.5
  }

  // freqMin / freqMax (Hz), passes (1 = no subtraction), maxCandidates,
  // osdOrder (0, 1, 2); omitted values keep the defaults.
  configure({ freqMin = 0, freqMax = 0, passes = 0, maxCandidates = 0, osdOrder = -1 } = {}) {
    this.m.x.ft8_configure(this.h, freqMin, freqMax, passes, maxCandidates, osdOrder);
  }

  // Remembers a callsign so hashed calls (<...>) resolve, e.g. your own.
  addCall(call) {
    const [p, n] = this.m.putString(call);
    this.m.x.ft8_add_call(this.h, p, n);
    this.m.x.ft8_free(p, Math.max(1, n));
  }

  // Decodes one slot: samples[0] is at the slot boundary, any sample rate
  // (resampled to 12 kHz inside). Returns an array of decode objects
  // (see README: mode, slot, dt, freq, snr, text, kind, to, de, grid, ...).
  decode(samples, sampleRate, slotTime) {
    const [p, n] = this.m.putF32(samples);
    const r = this.m.x.ft8_decode(this.h, p, samples.length, sampleRate, slotTime);
    const json = this.m.readCString(r);
    this.m.x.ft8_free(p, n);
    return JSON.parse(json);
  }

  // Streaming: append audio of the current slot (one rate per slot) ...
  push(samples, sampleRate) {
    const [p, n] = this.m.putF32(samples);
    const total = this.m.x.ft8_push(this.h, p, samples.length, sampleRate);
    this.m.x.ft8_free(p, n);
    return total;
  }

  // ... and decode it at the end of the slot (clears the buffer).
  decodeBuffer(slotTime) {
    return JSON.parse(this.m.readCString(this.m.x.ft8_decode_buffer(this.h, slotTime)));
  }

  // Audio of a transmission of `text` at 12 kHz, tone 0 at f0 Hz, peak 1.0
  // (start it 0.5 s after the slot boundary). Throws on unpackable text.
  encode(text, f0 = 1500) {
    const [p, n] = this.m.putString(text);
    const outPtr = this.m.x.ft8_alloc(4);
    const pcm = this.m.x.ft8_encode(this.h, p, n, f0, outPtr);
    const count = new Uint32Array(this.m.x.memory.buffer, outPtr, 1)[0];
    this.m.x.ft8_free(outPtr, 4);
    this.m.x.ft8_free(p, Math.max(1, n));
    if (count === 0) throw new Error(JSON.parse(this.m.readCString(pcm)).error);
    return new Float32Array(this.m.x.memory.buffer, pcm, count).slice();
  }

  free() {
    if (this.h) this.m.x.ft8_decoder_free(this.h);
    this.h = 0;
  }
}

// Minimal WAV reader (PCM 16-bit / float 32-bit, first channel) for tests.
export function readWav(arrayBuffer) {
  const v = new DataView(arrayBuffer);
  const tag = (o) => String.fromCharCode(v.getUint8(o), v.getUint8(o + 1), v.getUint8(o + 2), v.getUint8(o + 3));
  if (tag(0) !== 'RIFF' || tag(8) !== 'WAVE') throw new Error('not a WAV file');
  let pos = 12, fmt = null;
  while (pos + 8 <= v.byteLength) {
    const id = tag(pos), len = v.getUint32(pos + 4, true), body = pos + 8;
    if (id === 'fmt ') {
      fmt = { format: v.getUint16(body, true), channels: v.getUint16(body + 2, true),
              rate: v.getUint32(body + 4, true), bits: v.getUint16(body + 14, true) };
    } else if (id === 'data' && fmt) {
      const step = fmt.channels * fmt.bits / 8, n = Math.floor(Math.min(len, v.byteLength - body) / step);
      const out = new Float32Array(n);
      for (let i = 0; i < n; i++) {
        const o = body + i * step;
        out[i] = fmt.bits === 16 ? v.getInt16(o, true) / 32768 : v.getFloat32(o, true);
      }
      return { samples: out, sampleRate: fmt.rate };
    }
    pos = body + len + (len & 1);
  }
  throw new Error('no data chunk');
}
