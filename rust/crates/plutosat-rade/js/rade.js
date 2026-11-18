// plutosat-rade: loader and wrapper for the WebAssembly build of RADE V1
// (no wasm-bindgen; the module exports the plain C API of csrc/rade_wasm.h).
//
//   import { loadRade } from './rade.js';
//   const rade = await loadRade('plutosat_rade.wasm');      // URL, or the bytes
//   const tx = rade.tx({ speechRate: 48000, modemRate: 48000 });
//   const modem = tx.push(micFloat32);   // Float32Array, maybe empty (120 ms frames)
//   const tail = tx.end();               // last frame + end-of-over frame
//   const rx = rade.rx({ modemRate: 12000, speechRate: 48000 });
//   const { audio, sync, snr, freqOffset, eoo } = rx.push(ssbAudioFloat32);
//
// Audio is float, full scale +-1. The modem audio TX gives out peaks near
// +-0.5 (rade_tx_wav's int16 scaling); RX expects the same level, a few dB
// either way is fine (RADE V1 has no input AGC, so far off levels hurt).
// Works in a window, a Worker and in Node (pass the bytes instead of a URL).
// The module imports nothing; all memory is its own linear memory.

export async function loadRade(source) {
  let instance;
  if (source instanceof ArrayBuffer || ArrayBuffer.isView(source)) {
    ({ instance } = await WebAssembly.instantiate(source, {}));
  } else if (typeof WebAssembly.instantiateStreaming === 'function') {
    try {
      ({ instance } = await WebAssembly.instantiateStreaming(fetch(source), {}));
    } catch {
      // servers without application/wasm: fall back to an ArrayBuffer
      const bytes = await (await fetch(source)).arrayBuffer();
      ({ instance } = await WebAssembly.instantiate(bytes, {}));
    }
  } else {
    const bytes = await (await fetch(source)).arrayBuffer();
    ({ instance } = await WebAssembly.instantiate(bytes, {}));
  }
  return new RadeModule(instance.exports);
}

/** Feature vector layout: 36 floats per 10 ms frame (the first 20 are used). */
export const RADE_FEATURES = 36;
/** One RADE V1 modem frame: 120 ms. */
export const RADE_FRAME_SECONDS = 0.12;

export class RadeModule {
  constructor(exports) {
    this.x = exports;
    this.inPtr = 0;
    this.inCap = 0;
  }

  // Views must be re-created after every call: the memory may grow.
  f32(ptr, n) { return new Float32Array(this.x.memory.buffer, ptr, n); }

  /** Copies samples into a scratch input buffer; returns its address. */
  put(samples) {
    if (samples.length > this.inCap) {
      if (this.inPtr) this.x.free(this.inPtr);
      this.inCap = Math.max(samples.length, 4096);
      this.inPtr = this.x.malloc(this.inCap * 4);
      if (!this.inPtr) throw new Error('RADE: out of memory');
    }
    this.f32(this.inPtr, samples.length).set(samples);
    return this.inPtr;
  }

  tx({ speechRate = 16000, modemRate = 8000 } = {}) { return new RadeTx(this, speechRate, modemRate); }
  rx({ modemRate = 8000, speechRate = 16000 } = {}) { return new RadeRx(this, modemRate, speechRate); }
}

export class RadeTx {
  constructor(mod, speechRate, modemRate) {
    this.m = mod;
    this.speechRate = speechRate;
    this.modemRate = modemRate;
    this.h = mod.x.radew_tx_new(speechRate, modemRate);
    if (!this.h) throw new Error(`RADE TX: unsupported rates ${speechRate} / ${modemRate} Hz`);
  }

  _out(n) {
    if (n < 0) throw new Error('RADE TX failed');
    return this.m.f32(this.m.x.radew_tx_out(this.h), n).slice();
  }

  /** Speech in (speechRate) -> modem audio out (modemRate), possibly empty. */
  push(speech) {
    if (!speech.length) return new Float32Array(0);
    return this._out(this.m.x.radew_tx_push(this.h, this.m.put(speech), speech.length));
  }

  /** End of over: the zero-padded last frame and the EOO frame. */
  end() { return this._out(this.m.x.radew_tx_end(this.h)); }

  /** Tests: keep every encoded feature vector. */
  logFeatures(on = true) { this.m.x.radew_tx_log_features(this.h, on ? 1 : 0); }
  logged() { return this.m.f32(this.m.x.radew_tx_logged(this.h), this.m.x.radew_tx_n_logged(this.h)).slice(); }

  free() { if (this.h) this.m.x.radew_tx_free(this.h); this.h = 0; }
}

export class RadeRx {
  constructor(mod, modemRate, speechRate) {
    this.m = mod;
    this.modemRate = modemRate;
    this.speechRate = speechRate;
    this.h = mod.x.radew_rx_new(modemRate, speechRate);
    if (!this.h) throw new Error(`RADE RX: unsupported rates ${modemRate} / ${speechRate} Hz`);
    this.lastEoo = 0;
  }

  /**
   * Modem audio in (modemRate) -> { audio (speechRate, possibly empty),
   * sync, snr (dB in 3 kHz, while in sync), freqOffset (Hz), eoo (an end of
   * over was received in this block) }.
   */
  push(modem) {
    const x = this.m.x;
    const n = modem.length ? x.radew_rx_push(this.h, this.m.put(modem), modem.length) : 0;
    if (n < 0) throw new Error('RADE RX failed');
    const audio = this.m.f32(x.radew_rx_out(this.h), n).slice();
    const eooCount = x.radew_rx_eoo_count(this.h);
    const eoo = eooCount !== this.lastEoo;
    this.lastEoo = eooCount;
    return { audio, sync: !!x.radew_rx_sync(this.h), snr: x.radew_rx_snr(this.h), freqOffset: x.radew_rx_freq_offset(this.h), eoo };
  }

  /** The soft bits (+-1) of the last end-of-over frame. */
  eooBits() { return this.m.f32(this.m.x.radew_rx_eoo_bits(this.h), this.m.x.radew_rx_n_eoo_bits(this.h)).slice(); }

  logFeatures(on = true) { this.m.x.radew_rx_log_features(this.h, on ? 1 : 0); }
  logged() { return this.m.f32(this.m.x.radew_rx_logged(this.h), this.m.x.radew_rx_n_logged(this.h)).slice(); }

  free() { if (this.h) this.m.x.radew_rx_free(this.h); this.h = 0; }
}

/**
 * radae's feature loss (loss.py / distortion_loss on the 20 used features),
 * with the decoded sequence time-aligned to the sent one (+-1 s): the
 * figure rade_c's and radae's tests use (about 0.1 or less on a clean
 * channel, < 0.3 at the operating point). Returns { loss, acqTime }.
 */
export function featureLoss(sent, decoded, nf = RADE_FEATURES) {
  const pad = 100;
  const ntx = Math.floor(sent.length / nf), nrx = Math.floor(decoded.length / nf);
  const n = ntx + 2 * pad;
  if (!nrx || nrx >= n) return { loss: NaN, acqTime: NaN };
  const y = new Float32Array(n * nf);
  y.set(sent.subarray(0, ntx * nf), pad * nf);
  const frame = (a, b) => {
    let s = 0;
    for (let i = 0; i < 18; i++) s += (decoded[b + i] - y[a + i]) ** 2;
    const w = Math.max(0, y[a + 19] + 0.5) ** 2;
    s += 3 * (10 / 18) * Math.abs(2 * (decoded[b + 18] - y[a + 18])) * w + (1 / 18) * (decoded[b + 19] - y[a + 19]) ** 2;
    return s / 20;
  };
  let best = Infinity, bestStart = 0;
  for (let st = 0; st < n - nrx; st++) {
    let s = 0;
    for (let f = 0; f < nrx; f++) s += frame((st + f) * nf, f * nf);
    s /= nrx;
    if (s < best) { best = s; bestStart = st; }
  }
  return { loss: best, acqTime: (bestStart - pad) * 0.01 };
}

/** Reads a mono or multi-channel 16-bit / float WAV (channel 0). */
export function readWav(buf) {
  const v = new DataView(buf instanceof ArrayBuffer ? buf : buf.buffer, buf.byteOffset ?? 0, buf.byteLength);
  let p = 12, rate = 0, ch = 1, bits = 16, fmt = 1;
  while (p + 8 <= v.byteLength) {
    const id = String.fromCharCode(v.getUint8(p), v.getUint8(p + 1), v.getUint8(p + 2), v.getUint8(p + 3));
    const len = v.getUint32(p + 4, true);
    if (id === 'fmt ') {
      fmt = v.getUint16(p + 8, true); ch = v.getUint16(p + 10, true);
      rate = v.getUint32(p + 12, true); bits = v.getUint16(p + 22, true);
    } else if (id === 'data') {
      const bps = bits / 8, n = Math.floor(Math.min(len, v.byteLength - p - 8) / (bps * ch));
      const out = new Float32Array(n);
      for (let i = 0; i < n; i++) {
        const o = p + 8 + i * bps * ch;
        out[i] = fmt === 3 ? v.getFloat32(o, true) : v.getInt16(o, true) / 32768;
      }
      return { samples: out, sampleRate: rate };
    }
    p += 8 + len + (len & 1);
  }
  throw new Error('not a WAV file');
}

/** A mono 16-bit WAV file of float samples. */
export function writeWav(samples, rate) {
  const b = new ArrayBuffer(44 + samples.length * 2), v = new DataView(b);
  const s = (o, t) => { for (let i = 0; i < 4; i++) v.setUint8(o + i, t.charCodeAt(i)); };
  s(0, 'RIFF'); v.setUint32(4, 36 + samples.length * 2, true); s(8, 'WAVE'); s(12, 'fmt ');
  v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
  v.setUint32(24, rate, true); v.setUint32(28, rate * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true);
  s(36, 'data'); v.setUint32(40, samples.length * 2, true);
  for (let i = 0; i < samples.length; i++) v.setInt16(44 + 2 * i, Math.max(-32767, Math.min(32767, Math.round(samples[i] * 32768))), true);
  return new Uint8Array(b);
}
