// The transmit encoders: WebCodecs VideoEncoder and AudioEncoder with the
// low-latency settings (latencyMode "realtime", constant bit rate, key
// frames every keyint frames and on request, H.264 / H.265 in Annex B),
// the encoded chunks handed on with their capture time stamps.
//
//   const enc = new TxEncoder({ onChunk(c) { ... } });
//   await enc.configureVideo('h265', settings);   // settings: encoderSettings() (plan.js)
//   enc.encodeVideo(frame);                       // closes the frame
//   await enc.configureAudio('opus', settings, 1);
//   enc.encodeAudio(audioData);                   // closes the data
//   enc.requestKeyFrame();  enc.setVideoBitrate(bps);  enc.close();
import { videoCodecStrings, videoEncoderConfig, audioEncoderConfig } from './plan.js';

const now = () => performance.now();

class Rate {
  constructor(win = 2) { this.win = win; this.items = []; }
  add(t, bytes) { this.items.push([t, bytes]); while (this.items.length && this.items[0][0] < t - this.win * 1000) this.items.shift(); }
  bps(t) {
    while (this.items.length && this.items[0][0] < t - this.win * 1000) this.items.shift();
    if (this.items.length < 2) return 0;
    return (this.items.reduce((a, x) => a + x[1], 0) * 8) / (this.win);
  }
  fps(t) { this.bps(t); return this.items.length / this.win; }
}

/** The first codec string of the list the browser's encoder takes, with the config. */
export async function findVideoConfig(codec, settings, opts = {}) {
  if (typeof VideoEncoder !== 'function') return null;
  for (const hw of ['no-preference', 'prefer-software']) {
    for (const s of videoCodecStrings(codec, settings.width, settings.height, settings.fps)) {
      for (const mode of ['constant', 'variable']) {
        const cfg = videoEncoderConfig(codec, s, settings, { bitrateMode: mode, hardwareAcceleration: hw, ...opts });
        const r = await VideoEncoder.isConfigSupported(cfg).catch(() => ({ supported: false }));
        if (r.supported) return cfg;
        // without format "annexb" (then the encoder gives avcC / hvcC and the daemon converts)
        if (cfg.avc || cfg.hevc) {
          const c2 = { ...cfg }; delete c2.avc; delete c2.hevc;
          const r2 = await VideoEncoder.isConfigSupported(c2).catch(() => ({ supported: false }));
          if (r2.supported) return c2;
        }
      }
    }
  }
  return null;
}

export async function findAudioConfig(codec, settings, channels = 1) {
  if (typeof AudioEncoder !== 'function' || codec === 'none') return null;
  const cfg = audioEncoderConfig(codec, settings, channels);
  const r = await AudioEncoder.isConfigSupported(cfg).catch(() => ({ supported: false }));
  if (r.supported) return cfg;
  const c2 = { ...cfg }; delete c2.bitrateMode;
  const r2 = await AudioEncoder.isConfigSupported(c2).catch(() => ({ supported: false }));
  return r2.supported ? c2 : null;
}

/** Which codecs this browser can encode, for the codec choices: {h264, h265, av1, opus, aac}. */
export async function probeEncoders() {
  const s = { width: 640, height: 360, fps: 25, videoBps: 400000, audioBps: 32000, opusFrameMs: 20 };
  const out = {};
  for (const c of ['h265', 'h264', 'av1']) out[c] = !!(await findVideoConfig(c, s));
  for (const c of ['opus', 'aac']) out[c] = !!(await findAudioConfig(c, s, 1));
  return out;
}

export class TxEncoder extends EventTarget {
  constructor({ onChunk } = {}) {
    super();
    this.onChunk = onChunk;
    this.venc = null; this.vcodec = null; this.vcfg = null; this.vdesc = null;
    this.aenc = null; this.acodec = null; this.acfg = null; this.adesc = null;
    this.keyint = 50;
    this.sinceKey = Infinity;
    this.keyWanted = true;
    this.maxQueue = 2;
    this.skip = 1;                 // encode every skip-th frame (the rate control thins the frame rate)
    this._frameNo = 0;
    this.encodeMs = null;          // capture -> encoded, EMA
    this.rates = { video: new Rate(), audio: new Rate() };
    this.counters = { videoIn: 0, videoOut: 0, keyFrames: 0, dropped: 0, audioIn: 0, audioOut: 0, errors: 0, keyRequests: 0, reconfigs: 0, thinned: 0 };
    this.lastError = null;
    this.lastKeyBytes = 0;
    this.avgDeltaBytes = 0;
  }

  _emitChange(type, detail) { this.dispatchEvent(new CustomEvent(type, { detail })); }

  // ---------------------------------------------------------------- video

  /** Configure (or reconfigure) the video encoder; throws when the browser cannot. Returns the config. */
  async configureVideo(codec, settings) {
    const cfg = await findVideoConfig(codec, settings);
    if (!cfg) throw new Error(`This browser cannot encode ${codec.toUpperCase()} at ${settings.width}x${settings.height} (WebCodecs VideoEncoder)`);
    const same = this.venc && this.venc.state === 'configured' && this.vcodec === codec;
    if (!same) {
      this.closeVideo();
      this.venc = new VideoEncoder({
        output: (chunk, meta) => this._videoOut(chunk, meta),
        error: (e) => { this.counters.errors++; this.lastError = e.message; this._emitChange('error', { kind: 'video', message: e.message }); },
      });
    }
    this.venc.configure(cfg);
    this.vcodec = codec; this.vcfg = cfg;
    this.keyint = settings.keyintFrames;
    this.keyWanted = true;
    this.counters.reconfigs++;
    return cfg;
  }

  /** A new target bit rate (reconfigures in place: same codec and size). */
  setVideoBitrate(bps) {
    if (!this.venc || this.venc.state !== 'configured' || !this.vcfg || Math.abs(this.vcfg.bitrate - bps) < 1) return;
    this.vcfg = { ...this.vcfg, bitrate: Math.round(bps) };
    try { this.venc.configure(this.vcfg); this.counters.reconfigs++; } catch (e) { this.lastError = e.message; }
  }

  setKeyInterval(frames) { this.keyint = Math.max(1, frames); }

  requestKeyFrame() { this.keyWanted = true; this.counters.keyRequests++; }

  /** Encode one frame (closes it). Frames are dropped while the encoder is behind (low latency first). */
  encodeVideo(frame) {
    const e = this.venc;
    if (!e || e.state !== 'configured') { frame.close(); return false; }
    this.counters.videoIn++;
    if (this.skip > 1 && (this._frameNo++ % this.skip) !== 0 && !this.keyWanted) { this.counters.thinned++; frame.close(); return false; }
    if (e.encodeQueueSize > this.maxQueue) { this.counters.dropped++; frame.close(); return false; }
    // the key frame interval stays in time: keyint frames of the capture rate
    const key = this.keyWanted || this.sinceKey + 1 >= Math.max(1, Math.round(this.keyint / this.skip));
    try {
      e.encode(frame, { keyFrame: key });
      if (key) { this.keyWanted = false; this.sinceKey = 0; } else this.sinceKey++;
    } catch (err) { this.counters.errors++; this.lastError = err.message; }
    frame.close();
    return true;
  }

  _videoOut(chunk, meta) {
    const data = new Uint8Array(chunk.byteLength);
    chunk.copyTo(data);
    const t = now();
    this.counters.videoOut++;
    const key = chunk.type === 'key';
    if (key) { this.counters.keyFrames++; this.lastKeyBytes = data.byteLength; } else this.avgDeltaBytes = this.avgDeltaBytes ? this.avgDeltaBytes * 0.9 + data.byteLength * 0.1 : data.byteLength;
    this.rates.video.add(t, data.byteLength);
    const lat = t - chunk.timestamp / 1000;
    if (lat >= 0 && lat < 5000) this.encodeMs = this.encodeMs == null ? lat : this.encodeMs * 0.9 + lat * 0.1;
    const d = meta?.decoderConfig?.description;
    if (d && d.byteLength) {
      const b = new Uint8Array(d instanceof ArrayBuffer ? d : d.buffer, d.byteOffset ?? 0, d.byteLength);
      if (!sameBytes(b, this.vdesc)) { this.vdesc = b.slice(); this._emitChange('description', { kind: 'video', description: this.vdesc }); }
    }
    this.onChunk?.({ kind: 'video', codec: this.vcodec, data, key, timestampUs: chunk.timestamp, durationUs: chunk.duration ?? 0 });
  }

  // ---------------------------------------------------------------- audio

  async configureAudio(codec, settings, channels = 1) {
    this.closeAudio();
    if (codec === 'none') return null;
    const cfg = await findAudioConfig(codec, settings, channels);
    if (!cfg) throw new Error(`This browser cannot encode ${codec === 'aac' ? 'AAC' : 'Opus'} (WebCodecs AudioEncoder)`);
    this.aenc = new AudioEncoder({
      output: (chunk, meta) => this._audioOut(chunk, meta),
      error: (e) => { this.counters.errors++; this.lastError = e.message; this._emitChange('error', { kind: 'audio', message: e.message }); },
    });
    this.aenc.configure(cfg);
    this.acodec = codec; this.acfg = cfg;
    return cfg;
  }

  encodeAudio(ad) {
    const e = this.aenc;
    if (!e || e.state !== 'configured') { ad.close(); return; }
    if (ad.sampleRate !== this.acfg.sampleRate || ad.numberOfChannels !== this.acfg.numberOfChannels) { ad.close(); return; }
    this.counters.audioIn++;
    try { e.encode(ad); } catch (err) { this.counters.errors++; this.lastError = err.message; }
    ad.close();
  }

  _audioOut(chunk, meta) {
    const data = new Uint8Array(chunk.byteLength);
    chunk.copyTo(data);
    this.counters.audioOut++;
    this.rates.audio.add(now(), data.byteLength);
    const d = meta?.decoderConfig?.description;
    if (d && d.byteLength && this.acodec === 'aac') {
      const b = new Uint8Array(d instanceof ArrayBuffer ? d : d.buffer, d.byteOffset ?? 0, d.byteLength);
      if (!sameBytes(b, this.adesc)) { this.adesc = b.slice(); this._emitChange('description', { kind: 'audio', description: this.adesc }); }
    }
    this.onChunk?.({ kind: 'audio', codec: this.acodec, data, key: true, timestampUs: chunk.timestamp, durationUs: chunk.duration ?? 0 });
  }

  // ---------------------------------------------------------------- misc

  stats() {
    const t = now();
    return {
      video: { codec: this.vcfg?.codec ?? null, width: this.vcfg?.width ?? 0, height: this.vcfg?.height ?? 0, bitrate: this.vcfg?.bitrate ?? 0,
        bitrateMode: this.vcfg?.bitrateMode ?? null, hw: this.vcfg?.hardwareAcceleration ?? null, format: this.vcfg?.avc?.format ?? this.vcfg?.hevc?.format ?? (this.vcodec === 'av1' ? 'obu' : 'length-prefixed'),
        outBps: this.rates.video.bps(t), fps: this.rates.video.fps(t), queue: this.venc?.encodeQueueSize ?? 0, keyint: this.keyint, skip: this.skip },
      audio: { codec: this.acfg?.codec ?? null, bitrate: this.acfg?.bitrate ?? 0, outBps: this.rates.audio.bps(t), channels: this.acfg?.numberOfChannels ?? 0 },
      encodeMs: this.encodeMs, counters: { ...this.counters }, lastError: this.lastError,
      keyBytes: this.lastKeyBytes, deltaBytes: Math.round(this.avgDeltaBytes),
    };
  }

  closeVideo() {
    try { if (this.venc && this.venc.state !== 'closed') this.venc.close(); } catch { /* closed */ }
    this.venc = null; this.vcfg = null; this.vcodec = null; this.vdesc = null; this.sinceKey = Infinity;
  }

  closeAudio() {
    try { if (this.aenc && this.aenc.state !== 'closed') this.aenc.close(); } catch { /* closed */ }
    this.aenc = null; this.acfg = null; this.acodec = null; this.adesc = null;
  }

  close() { this.closeVideo(); this.closeAudio(); }
}

function sameBytes(a, b) {
  if (!a || !b || a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) if (a[i] !== b[i]) return false;
  return true;
}
