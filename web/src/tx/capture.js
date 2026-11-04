// Transmit sources: the picture (camera, screen, or the test pattern)
// drawn into a canvas at the encoder's size and frame rate, each frame a
// VideoFrame stamped with its capture time (performance.now(), µs); the
// sound (microphone through an AudioWorklet, or the test tone made in
// JavaScript) as AudioData on the same clock.
//
//   const v = new VideoCapture({ onFrame(frame, info) { ...; frame.close(); } });
//   await v.start('camera', { width: 640, height: 360, fps: 25, deviceId });
//   const a = new AudioCapture({ onData(audioData) { ... } });
//   await a.start('mic', { channels: 1 });
import { drawPattern, beepAt } from './pattern.js';
import { StampClock } from './plan.js';

const nowUs = () => performance.now() * 1000;

export const VIDEO_SOURCES = [['pattern', 'Test pattern (clock)'], ['camera', 'Camera'], ['screen', 'Screen or window']];
export const AUDIO_SOURCES = [['tone', 'Test tone (beeps each second)'], ['mic', 'Microphone'], ['none', 'Silence']];

/** Whether this browser can capture and encode at all. */
export function captureSupport() {
  const md = globalThis.navigator?.mediaDevices;
  return {
    secure: typeof isSecureContext === 'boolean' ? isSecureContext : true,
    videoEncoder: typeof VideoEncoder === 'function',
    audioEncoder: typeof AudioEncoder === 'function',
    videoFrame: typeof VideoFrame === 'function',
    camera: !!md?.getUserMedia,
    screen: !!md?.getDisplayMedia,
    worklet: typeof AudioWorkletNode === 'function',
  };
}

export class VideoCapture extends EventTarget {
  constructor({ onFrame } = {}) {
    super();
    this.onFrame = onFrame;
    this.canvas = document.createElement('canvas');
    this.g = this.canvas.getContext('2d', { alpha: false, willReadFrequently: false });
    this.kind = null;
    this.stream = null;
    this.video = null;
    this.width = 640; this.height = 360; this.fps = 25;
    this.frame = 0;
    this.callsign = '';
    this.running = false;
    this.stats = { frames: 0, late: 0, captureAgeMs: null, sourceWidth: 0, sourceHeight: 0 };
    this._timer = 0;
    this._next = 0;
    this._lastCapture = null;     // rVFC captureTime of the newest camera frame (ms, performance.now clock)
  }

  setFormat({ width, height, fps }) {
    if (width && height && (width !== this.width || height !== this.height)) {
      this.width = width; this.height = height;
      this.canvas.width = width; this.canvas.height = height;
    }
    if (fps) this.fps = fps;
  }

  /**
   * @param {'pattern'|'camera'|'screen'} kind
   * @param {{width:number, height:number, fps:number, deviceId?:string, callsign?:string}} o
   */
  async start(kind, o) {
    this.stop();
    this.setFormat(o);
    this.canvas.width = this.width; this.canvas.height = this.height;
    this.callsign = o.callsign ?? '';
    if (kind === 'camera' || kind === 'screen') {
      const md = navigator.mediaDevices;
      const stream = kind === 'camera'
        ? await md.getUserMedia({ video: { deviceId: o.deviceId ? { exact: o.deviceId } : undefined, width: { ideal: this.width }, height: { ideal: this.height }, frameRate: { ideal: this.fps } }, audio: false })
        : await md.getDisplayMedia({ video: { frameRate: { ideal: this.fps, max: 30 } }, audio: false });
      this.stream = stream;
      const v = document.createElement('video');
      v.muted = true; v.playsInline = true; v.autoplay = true;
      v.srcObject = stream;
      await v.play().catch(() => {});
      this.video = v;
      const track = stream.getVideoTracks()[0];
      track?.addEventListener('ended', () => { if (this.stream === stream) { this.stop(); this.dispatchEvent(new CustomEvent('ended', { detail: { kind } })); } });
      if (v.requestVideoFrameCallback) {
        const cb = (_t, meta) => {
          if (this.video !== v) return;
          this._lastCapture = meta.captureTime ?? null;
          this.stats.sourceWidth = meta.width; this.stats.sourceHeight = meta.height;
          v.requestVideoFrameCallback(cb);
        };
        v.requestVideoFrameCallback(cb);
      }
    }
    this.kind = kind;
    this.running = true;
    this.frame = 0;
    this._next = performance.now();
    this._tick();
  }

  _tick() {
    if (!this.running) return;
    const period = 1000 / this.fps;
    const t = performance.now();
    if (t - this._next > period) { this.stats.late++; this._next = t; }
    this._capture(t);
    this._next += period;
    this._timer = setTimeout(() => this._tick(), Math.max(0, this._next - performance.now()));
  }

  _capture(t) {
    const { g, width: w, height: h } = this;
    let stampMs = t;
    if (this.kind === 'pattern') {
      drawPattern(g, w, h, t, { callsign: this.callsign, frame: this.frame, label: `${w}x${h} ${+this.fps.toFixed(2)} fps` });
    } else if (this.video && this.video.readyState >= 2) {
      const v = this.video, vw = v.videoWidth, vh = v.videoHeight;
      g.fillStyle = '#000'; g.fillRect(0, 0, w, h);
      if (vw && vh) {
        const s = Math.min(w / vw, h / vh), dw = vw * s, dh = vh * s;
        g.drawImage(v, (w - dw) / 2, (h - dh) / 2, dw, dh);
        this.stats.sourceWidth = vw; this.stats.sourceHeight = vh;
      }
      // the camera's own capture time when the browser reports it (rVFC metadata.captureTime)
      if (this._lastCapture != null && t - this._lastCapture < 500 && this._lastCapture <= t) stampMs = this._lastCapture;
    } else return;
    this.stats.captureAgeMs = t - stampMs;
    this.frame++;
    this.stats.frames++;
    if (!this.onFrame) return;
    const frame = new VideoFrame(this.canvas, { timestamp: Math.round(stampMs * 1000), duration: Math.round(1e6 / this.fps) });
    this.onFrame(frame, { captureMs: stampMs, drawnMs: t, index: this.frame });
  }

  stop() {
    this.running = false;
    clearTimeout(this._timer);
    if (this.stream) for (const tr of this.stream.getTracks()) tr.stop();
    this.stream = null;
    if (this.video) { this.video.srcObject = null; this.video = null; }
    this._lastCapture = null;
    this.kind = null;
  }
}

// The capture worklet: the input in blocks of 4 render quanta (512
// frames), planar Float32, posted with the context's frame counter.
const WORKLET = `
class PsCapture extends AudioWorkletProcessor {
  constructor(o) { super(); this.ch = o.processorOptions.channels; this.n = 512; this.buf = new Float32Array(this.ch * this.n); this.fill = 0; }
  process(inputs) {
    const inp = inputs[0];
    const len = inp && inp.length ? inp[0].length : 128;
    for (let c = 0; c < this.ch; c++) {
      const src = inp && inp.length ? inp[Math.min(c, inp.length - 1)] : null;
      const off = c * this.n + this.fill;
      if (src) this.buf.set(src.subarray(0, Math.min(len, this.n - this.fill)), off); else this.buf.fill(0, off, off + len);
    }
    this.fill += len;
    if (this.fill >= this.n) {
      this.port.postMessage({ data: this.buf, frames: this.n, frame: currentFrame }, [this.buf.buffer]);
      this.buf = new Float32Array(this.ch * this.n);
      this.fill = 0;
    }
    return true;
  }
}
registerProcessor('ps-capture', PsCapture);
`;

export class AudioCapture extends EventTarget {
  constructor({ onData } = {}) {
    super();
    this.onData = onData;
    this.kind = null;
    this.channels = 1;
    this.sampleRate = 48000;
    this.ctx = null;
    this.stream = null;
    this.node = null;
    this.peak = 0;
    this.clock = new StampClock({ sampleRate: 48000 });
    this.stats = { blocks: 0, rebases: 0 };
    this._timer = 0;
  }

  /**
   * @param {'mic'|'tone'|'none'} kind
   * @param {{channels?:number, deviceId?:string}} o
   */
  async start(kind, { channels = 1, deviceId } = {}) {
    await this.stop();
    this.channels = channels;
    this.kind = kind;
    this.peak = 0;
    if (kind === 'none') { this.sampleRate = 48000; this._startGenerator(false); return; }
    if (kind === 'tone') { this.sampleRate = 48000; this._startGenerator(true); return; }
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: { deviceId: deviceId ? { exact: deviceId } : undefined, echoCancellation: false, noiseSuppression: false, autoGainControl: false, channelCount: { ideal: channels } },
      video: false,
    });
    this.stream = stream;
    const ctx = new AudioContext({ sampleRate: 48000, latencyHint: 'interactive' });
    this.ctx = ctx;
    this.sampleRate = ctx.sampleRate;
    this.clock = new StampClock({ sampleRate: ctx.sampleRate });
    const url = URL.createObjectURL(new Blob([WORKLET], { type: 'text/javascript' }));
    try { await ctx.audioWorklet.addModule(url); } finally { URL.revokeObjectURL(url); }
    const src = ctx.createMediaStreamSource(stream);
    const node = new AudioWorkletNode(ctx, 'ps-capture', {
      numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1],
      channelCount: channels, channelCountMode: 'explicit', channelInterpretation: 'speakers',
      processorOptions: { channels },
    });
    node.port.onmessage = (e) => this._block(e.data.data, e.data.frames, nowUs());
    // keep the node pulled: through a muted gain to the output
    const mute = ctx.createGain();
    mute.gain.value = 0;
    src.connect(node).connect(mute).connect(ctx.destination);
    this.node = node;
    await ctx.resume().catch(() => {});
  }

  _block(data, frames, arrivalUs) {
    const ts = this.clock.stamp(frames, arrivalUs);
    this.stats.rebases = this.clock.rebases;
    this._emit(data, frames, ts);
  }

  _emit(data, frames, ts) {
    let p = 0;
    for (let i = 0; i < data.length; i += 4) { const a = Math.abs(data[i]); if (a > p) p = a; }
    this.peak = Math.max(p, this.peak * 0.85);
    this.stats.blocks++;
    if (!this.onData) return;
    const ad = new AudioData({ format: 'f32-planar', sampleRate: this.sampleRate, numberOfFrames: frames, numberOfChannels: this.channels, timestamp: ts, data });
    this.onData(ad);
  }

  /** The tone (1 kHz, 100 ms beeps at every full second of the page clock, with the pattern's flash) or silence. */
  _startGenerator(tone) {
    const sr = this.sampleRate, block = 480, blockUs = (block / sr) * 1e6;
    let next = nowUs();
    let phase = 0;
    const step = (2 * Math.PI * 1000) / sr;
    const gen = () => {
      const limit = nowUs();
      if (limit - next > 500000) next = limit - blockUs;      // the tab slept: do not make up for it
      while (next + blockUs <= limit) {
        const data = new Float32Array(block * this.channels);
        if (tone) {
          for (let i = 0; i < block; i++) {
            const tMs = (next + (i / sr) * 1e6) / 1000;
            const v = beepAt(tMs) ? 0.35 * Math.sin(phase) : 0;
            phase += step;
            for (let c = 0; c < this.channels; c++) data[c * block + i] = v;
          }
          if (phase > 1e6) phase %= 2 * Math.PI;
        }
        this._emit(data, block, Math.round(next));
        next += blockUs;
      }
    };
    this._timer = setInterval(gen, 10);
  }

  level() { return this.peak; }

  async stop() {
    clearInterval(this._timer);
    this._timer = 0;
    if (this.node) { this.node.port.onmessage = null; this.node.disconnect(); this.node = null; }
    if (this.stream) for (const tr of this.stream.getTracks()) tr.stop();
    this.stream = null;
    if (this.ctx) { const c = this.ctx; this.ctx = null; await c.close().catch(() => {}); }
    this.clock.reset();
    this.kind = null;
  }
}

/** Camera and microphone choices (labels only after a permission was given). */
export async function listDevices() {
  try {
    const all = await navigator.mediaDevices.enumerateDevices();
    return {
      cameras: all.filter((d) => d.kind === 'videoinput').map((d, i) => ({ id: d.deviceId, label: d.label || `Camera ${i + 1}` })),
      mics: all.filter((d) => d.kind === 'audioinput').map((d, i) => ({ id: d.deviceId, label: d.label || `Microphone ${i + 1}` })),
    };
  } catch { return { cameras: [], mics: [] }; }
}
