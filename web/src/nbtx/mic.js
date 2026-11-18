// The microphone for narrowband SSB transmit (docs/api.md 8.3): the
// browser's audio input, resampled in an AudioWorklet to 12 kHz mono int16
// and cut into 20 ms blocks for the uplink's binary kind 18.
//
// `Resampler` is pure (node tests) and is also the worklet's code (its
// source is put into the worklet module).

export const MIC_RATE = 12000;
export const MIC_BLOCK = 240;          // 20 ms at 12 kHz
export const UP_KIND_MIC = 18;
export const UP_CODEC_S16 = 1;

/**
 * Any input rate -> 12 kHz: a windowed-sinc low-pass (5.4 kHz, 64 taps at
 * the input rate) and linear interpolation at the output instants. Feed
 * Float32 blocks; get Int16 blocks of `block` samples.
 */
export class Resampler {
  constructor(fsIn, { fsOut = 12000, block = 240, taps = 64, cutoff = 5400 } = {}) {
    this.fsIn = fsIn;
    this.step = fsIn / fsOut;
    this.block = block;
    const n = taps, c = cutoff / fsIn, h = new Float32Array(n);
    let sum = 0;
    for (let i = 0; i < n; i++) {
      const x = i - (n - 1) / 2;
      const s = x === 0 ? 2 * c : Math.sin(2 * Math.PI * c * x) / (Math.PI * x);
      const w = 0.42 - 0.5 * Math.cos((2 * Math.PI * i) / (n - 1)) + 0.08 * Math.cos((4 * Math.PI * i) / (n - 1));
      h[i] = s * w;
      sum += h[i];
    }
    for (let i = 0; i < n; i++) h[i] /= sum;
    this.h = h;
    this.hist = new Float32Array(n);   // the last n inputs (ring)
    this.hpos = 0;
    this.prev = 0;                     // the previous filtered sample
    this.pos = 0;                      // output instant, in input samples after `prev`
    this.out = new Int16Array(block);
    this.fill = 0;
    this.peak = 0;
  }

  _filter(x) {
    const n = this.h.length;
    this.hist[this.hpos] = x;
    this.hpos = (this.hpos + 1) % n;
    let acc = 0;
    for (let k = 0, j = this.hpos; k < n; k++, j = (j + 1) % n) acc += this.h[k] * this.hist[j];
    return acc;
  }

  /** Push input samples; calls `emit(Int16Array)` per complete block. */
  push(input, emit) {
    for (let i = 0; i < input.length; i++) {
      const a = Math.abs(input[i]);
      if (a > this.peak) this.peak = a;
      const y = this._filter(input[i]);
      // output instants between prev (0) and y (1)
      while (this.pos < 1) {
        const v = this.prev + (y - this.prev) * this.pos;
        const s = Math.max(-1, Math.min(1, v));
        this.out[this.fill++] = Math.round(s * 32767);
        if (this.fill === this.block) {
          emit(this.out);
          this.out = new Int16Array(this.block);
          this.fill = 0;
        }
        this.pos += this.step;
      }
      this.pos -= 1;
      this.prev = y;
    }
  }

  /** The input's peak since the last call (0..1). */
  takePeak() { const p = this.peak; this.peak = 0; return p; }
}

/** One uplink message of microphone audio (kind 18, the 32-byte header of 7.3). */
export function micMessage(seq, timestampUs, samples) {
  if (samples instanceof Float32Array) samples = floatToS16(samples);
  const out = new Uint8Array(32 + samples.length * 2);
  const dv = new DataView(out.buffer);
  dv.setUint8(0, 1);
  dv.setUint8(1, UP_KIND_MIC);
  dv.setUint16(4, 32, true);
  dv.setUint16(6, UP_CODEC_S16, true);
  dv.setUint32(8, seq >>> 0, true);
  dv.setBigInt64(16, BigInt(Math.round(timestampUs)), true);
  dv.setUint32(24, Math.round((samples.length / MIC_RATE) * 1e6), true);
  for (let i = 0; i < samples.length; i++) dv.setInt16(32 + 2 * i, samples[i], true);
  return out;
}

/** Float (+-1) -> int16, clipped. */
export function floatToS16(x) {
  const o = new Int16Array(x.length);
  for (let i = 0; i < x.length; i++) o[i] = Math.round(Math.max(-1, Math.min(1, x[i])) * 32767);
  return o;
}

// (the class as an expression: a minifier may have renamed it)
const WORKLET = () => `
const Resampler = (${Resampler.toString()});
class PsMic extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.raw = !!options?.processorOptions?.raw;
    this.rs = new Resampler(sampleRate);
    this.buf = new Float32Array(960);
    this.fill = 0;
    this.n = 0;
  }
  process(inputs) {
    const inp = inputs[0];
    if (inp && inp.length) {
      if (this.raw) {
        // the context's rate as it comes (RADE: 48 kHz speech), 20 ms blocks
        const x = inp[0];
        for (let i = 0; i < x.length; i++) {
          const a = Math.abs(x[i]);
          if (a > this.rs.peak) this.rs.peak = a;
          this.buf[this.fill++] = x[i];
          if (this.fill === this.buf.length) {
            this.port.postMessage({ raw: this.buf }, [this.buf.buffer]);
            this.buf = new Float32Array(960);
            this.fill = 0;
          }
        }
      } else this.rs.push(inp[0], (b) => this.port.postMessage({ samples: b, frame: currentFrame }, [b.buffer]));
      if (++this.n % 40 === 0) this.port.postMessage({ peak: this.rs.takePeak() });
    }
    return true;
  }
}
registerProcessor('ps-mic', PsMic);
`;

/**
 * The microphone: `start({deviceId})` asks for it (a permission prompt),
 * `onBlock(Int16Array, seq)` gets the 20 ms blocks at 12 kHz, `level()` the
 * recent peak (0..1). With `start({raw: true})` the context runs at 48 kHz
 * and `onRaw(Float32Array)` gets its samples unchanged instead (RADE's
 * encoder takes 48 kHz speech). `stop()` releases it.
 */
export class MicCapture extends EventTarget {
  constructor({ onBlock, onRaw } = {}) {
    super();
    this.onBlock = onBlock;
    this.onRaw = onRaw;
    this.ctx = null;
    this.stream = null;
    this.node = null;
    this.peak = 0;
    this.seq = 0;
    this.blocks = 0;
  }

  get running() { return !!this.node; }

  async start({ deviceId, raw = false } = {}) {
    await this.stop();
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: { deviceId: deviceId ? { exact: deviceId } : undefined, echoCancellation: false, noiseSuppression: false, autoGainControl: false, channelCount: { ideal: 1 } },
      video: false,
    });
    this.stream = stream;
    const ctx = new AudioContext(raw ? { sampleRate: 48000, latencyHint: 'interactive' } : { latencyHint: 'interactive' });
    this.raw = raw;
    this.ctx = ctx;
    const url = URL.createObjectURL(new Blob([WORKLET()], { type: 'text/javascript' }));
    try { await ctx.audioWorklet.addModule(url); } finally { URL.revokeObjectURL(url); }
    const src = ctx.createMediaStreamSource(stream);
    const node = new AudioWorkletNode(ctx, 'ps-mic', { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1], channelCount: 1, channelCountMode: 'explicit', processorOptions: { raw } });
    node.port.onmessage = (e) => {
      const d = e.data;
      if (d.peak != null) { this.peak = Math.max(d.peak, this.peak * 0.7); return; }
      if (d.raw) { this.blocks++; this.onRaw?.(d.raw); return; }
      this.blocks++;
      this.onBlock?.(d.samples, this.seq++);
    };
    const mute = ctx.createGain();
    mute.gain.value = 0;
    src.connect(node).connect(mute).connect(ctx.destination);
    this.node = node;
    await ctx.resume().catch(() => {});
  }

  level() { return this.peak; }

  async stop() {
    if (this.node) { this.node.port.onmessage = null; this.node.disconnect(); this.node = null; }
    if (this.stream) for (const tr of this.stream.getTracks()) tr.stop();
    this.stream = null;
    if (this.ctx) { const c = this.ctx; this.ctx = null; await c.close().catch(() => {}); }
    this.peak = 0;
  }
}
