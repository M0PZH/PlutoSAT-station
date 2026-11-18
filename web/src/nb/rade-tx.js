// RADE V1 transmit for the narrowband transmitter: speech (the microphone)
// in, RADE modem audio out, to be sent up exactly where the microphone's
// audio would go (the nbtx uplink, USB). The encoder runs in plutosat-rade's
// Worker (WebAssembly).
//
//   const enc = new RadeTxEncoder({ inputRate: ctx.sampleRate, outputRate: 12000 });
//   await enc.ready;
//   mic.onaudio = async (f32) => uplink.send(await enc.encode(f32));   // in order
//   ptt.onrelease = async () => { uplink.send(await enc.end()); ... };
//   enc.close();
//
// The hook for the transmitter (what the SSB path must do with this audio):
// - mode USB; the signal fills 750 - 2250 Hz of audio (30 carriers, 50 Hz
//   apart around 1500 Hz), so a 300 - 2700 Hz passband carries it whole;
// - no speech processing: compression 0 dB, no clipping, no mic EQ; the
//   modem audio peaks near 0.6 of full scale with about 4 dB of
//   peak-to-average; set the drive with the IQ level / attenuation, keep the
//   chain linear;
// - output comes in 120 ms modem frames (960 samples at 8 kHz, 1440 at
//   12 kHz) after the first 120 ms of speech: encode() often returns an
//   empty array; send whatever it returns, in order, back to back. The
//   uplink's jitter buffer (mic_buffer_ms) should be >= 150 ms so the bursts
//   don't underrun; a gap inside an over costs the receiver its sync;
// - end(): the last (zero-padded) frame and the end-of-over frame (another
//   ~150 ms): key up only after it has been sent. A RADE receiver uses the
//   EOO frame to end the over cleanly (and V1 can carry callsign bits in it).
// Speech in: float, full scale +-1, any rate in {8, 12, 16, 24, 32, 48} kHz
// (rational resampler inside; 44.1 kHz is not supported - open the
// AudioContext at 48 kHz).
import { createRadeWorker, radeWasmUrl } from './rade.js';

export const RADE_TX_FRAME_SECONDS = 0.12;

export class RadeTxEncoder {
  /**
   * @param {object} o
   * @param {number} [o.inputRate=48000]   speech rate (the AudioContext's)
   * @param {number} [o.outputRate=12000]  modem audio rate (the uplink's)
   * @param {() => Worker} [o.createWorker]  (tests)
   * @param {string|ArrayBuffer} [o.wasm]   the module's URL or bytes
   */
  constructor({ inputRate = 48000, outputRate = 12000, createWorker = null, wasm = null } = {}) {
    this.inputRate = inputRate;
    this.outputRate = outputRate;
    this.worker = (createWorker ?? createRadeWorker)();
    this.id = 0;
    this.pending = new Map();
    this.ready = new Promise((resolve, reject) => {
      this._ready = { resolve, reject };
    });
    this.worker.onmessage = (e) => this._onMessage(e.data);
    this.worker.onerror = (e) => { e.preventDefault?.(); this._failAll(new Error(e.message || 'the RADE worker failed to load')); };
    this.worker.postMessage({ type: 'init', wasm: wasm ?? radeWasmUrl(), tx: { speechRate: inputRate, modemRate: outputRate } });
  }

  /** Speech in -> the modem audio that is complete now (possibly empty). */
  encode(speech) { return this._send('tx', speech); }

  /** End of over: the last frame and the end-of-over frame. The encoder can be used again after. */
  end() { return this._send('txEnd'); }

  close() {
    this.worker?.terminate();
    this.worker = null;
    this._failAll(new Error('closed'));
  }

  _send(type, samples) {
    if (!this.worker) return Promise.reject(new Error('closed'));
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      if (samples) {
        const copy = Float32Array.from(samples);
        this.worker.postMessage({ type, id, samples: copy }, [copy.buffer]);
      } else {
        this.worker.postMessage({ type, id });
      }
    });
  }

  _failAll(err) {
    this._ready?.reject(err);
    for (const p of this.pending.values()) p.reject(err);
    this.pending.clear();
  }

  _onMessage(m) {
    if (m.type === 'ready') { this._ready.resolve(); return; }
    if (m.type === 'error') { this._failAll(new Error(m.message)); return; }
    if (m.type !== 'tx') return;
    const p = this.pending.get(m.id);
    this.pending.delete(m.id);
    p?.resolve(m.modem);
  }
}
