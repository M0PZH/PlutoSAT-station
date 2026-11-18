// DATV player for one receive slot: WebCodecs video and native audio, with
// software MPEG Layer II when the browser has no native decoder.
// hamui/media's AudioStreamPlayer (an AudioWorklet playout buffer) as the
// master clock, and a canvas. The sync rules, the clocks, the audio output and
// the PTS helpers come from hamui/media (they started here); this file is the
// glue: decoders, codec configuration, the decode lead, stats. Feed it the
// parsed binary messages of rxN.video / rxN.audio and the rx.media JSON.
//
//   const p = new Player(canvas, { serverClock });
//   p.setMedia(msg);  p.video(frame);  p.audio(frame);
//   await p.enableAudio();   // from a user gesture (autoplay rules)
//   p.setVolume(volume, muted);  p.level();  p.stats();  p.destroy();
//
// The audio buffer target has to cover the arrival jitter of the encoded
// frames (before the decoder, and before audio is held for the next key
// frame), so the player notes each audio frame's arrival with
// AudioStreamPlayer.noteArrival() when it comes in and pushes the decoded PCM
// with `arrival: false`.
import { SyncCore, ArrivalClock, VideoQueue, backlogPolicy, AudioStreamPlayer, ticksToUs, usToTicks, PTS_HZ } from 'hamui/media';
import { AudioFrameDecoder, audioSupport } from './audio-decoder.js';
import { bufferPolicy } from './buffering.js';
import { smoothArrival } from './arrival.js';
import { CODEC, codecName, videoCodecString, GENERIC_VIDEO_CODEC, isDisposable, parseAdts, adtsToAsc, parseMpegAudio, AAC_RATES } from './codecs.js';

const VIDEO_CODECS = new Set([CODEC.H264, CODEC.H265, CODEC.AV1]);
const SmoothArrivalClock = smoothArrival(ArrivalClock);
const now = () => performance.now() / 1000;
// decode video this far ahead of its decode time (decoder latency + margin)
const DECODE_LEAD = 0.25;

/** What this browser can do, for the support notice. */
export async function probeSupport() {
  const out = {
    secure: typeof isSecureContext === 'boolean' ? isSecureContext : true,
    videoDecoder: typeof VideoDecoder === 'function',
    audioDecoder: typeof AudioDecoder === 'function',
    worklet: typeof AudioWorkletNode === 'function',
    video: {}, audio: {}, audioBackends: {},
  };
  const v = { 'H.264': 'avc1.64001F', 'H.265': 'hev1.1.6.L93.B0', AV1: 'av01.0.08M.08' };
  const a = { AAC: { codec: 'mp4a.40.2' }, Opus: { codec: 'opus' }, MP2: { codec: 'mp4a.6B' } };
  for (const [k, codec] of Object.entries(v)) {
    out.video[k] = out.videoDecoder ? await VideoDecoder.isConfigSupported({ codec, optimizeForLatency: true }).then((r) => r.supported, () => false) : false;
  }
  for (const [k, c] of Object.entries(a)) {
    const result = await audioSupport({ ...c, ...(k === 'MP2' ? { layer: 2 } : {}), sampleRate: 48000, numberOfChannels: 2 });
    out.audio[k] = result.supported;
    out.audioBackends[k] = result.backend;
  }
  return out;
}

class Rate {
  constructor() { this.bytes = 0; this.count = 0; this.t0 = now(); this.bps = 0; this.fps = 0; }
  add(n) { this.bytes += n; this.count++; }
  tick() {
    const t = now(), dt = t - this.t0;
    if (dt < 0.5) return;
    this.bps = (this.bytes * 8) / dt; this.fps = this.count / dt;
    this.bytes = 0; this.count = 0; this.t0 = t;
  }
}

export class Player extends EventTarget {
  /**
   * @param {HTMLCanvasElement} canvas
   * @param {object} o
   * @param {{toLocal(us:number):number|null}} [o.serverClock]  daemon CLOCK_MONOTONIC µs -> performance.now() s
   * @param {number} [o.audioTarget]  audio buffer target, seconds (0.04..3)
   */
  constructor(canvas, { serverClock = null, audioTarget = 0.12, bufferMode = 'auto' } = {}) {
    super();
    this.canvas = canvas;
    this.ctx2d = canvas.getContext('2d', { alpha: false, desynchronized: true });
    this.serverClock = serverClock;
    const policy = bufferPolicy(bufferMode, audioTarget);
    this.bufferMode = policy.mode;
    this.audioTarget = policy.audio;
    // timelines and resync rules; with protocol 1.1 the frames carry the
    // daemon's timeline epoch, and a drop with the same epoch keeps the audio
    this.core = new SyncCore();
    // the audio output and master clock; the user's target is its minimum, arrival jitter raises it
    this.asp = new AudioStreamPlayer({ target: this.audioTarget, adaptive: policy.adaptive });
    this.asp.addEventListener('statechange', () => this._emit());
    // the clock without audio; a late frame does not freeze the picture (arrival.js)
    this.arrival = new SmoothArrivalClock({ target: policy.video });
    this.vq = new VideoQueue();
    this.media = null;
    this.vdec = null; this.vcfg = null; this.vState = 'idle'; this.vMsg = '';
    this.adec = null; this.acfg = null; this.audioBackend = null; this.aState = 'off'; this.aMsg = '';
    this.skipToKey = true;
    this.pendingVideo = [];            // encoded AUs waiting for their decode time
    this.feedSkipToKey = false;
    this.lastVideoAt = -Infinity;
    this.mediaAt = -Infinity;
    this.timelineAt = 0;
    this.videoArrivals = new Map();    // µs timestamp -> {at, server}
    this.audioArrivals = [];           // [{ticks, at, server}]
    this.rates = { video: new Rate(), audio: new Rate() };
    this.counters = { decodedVideo: 0, skippedBacklog: 0, decoderErrors: 0, audioDecoded: 0, audioUnsupportedDropped: 0, staleAudio: 0 };
    this.ema = { avOffset: null, videoLatency: null, videoServerLatency: null, audioLatency: null, audioServerLatency: null, pcrLead: null };
    this.size = { w: 0, h: 0 };
    this.destroyed = false;
    this.onDraw = null;                // (ctx2d, width, height) after each shown frame
    this._raf = requestAnimationFrame(() => this._render());
    this._onVis = () => { if (!document.hidden) this.skipToKey = true; };
    document.addEventListener('visibilitychange', this._onVis);
  }

  _emit() { this.dispatchEvent(new Event('change')); }
  _ema(k, v, a = 0.1) { this.ema[k] = this.ema[k] == null ? v : this.ema[k] + (v - this.ema[k]) * a; }

  // ------------------------------------------------------------- media info

  _videoUsable() {
    const v = this.media?.video;
    return !!v && VIDEO_CODECS.has(v.codec_id) && this.vState !== 'unsupported' && typeof VideoDecoder === 'function';
  }

  /** rx.media: codecs and service; null clears (slot stopped). */
  setMedia(m) {
    const prev = this.media;
    this.media = m;
    this.mediaAt = now();
    const vid = m?.video, aud = m?.audio;
    if (prev?.audio && (!aud || ['codec_id', 'codec_string', 'sample_rate', 'channels'].some(k => prev.audio[k] !== aud[k]))) {
      this._flushAudio();
      this.adec?.reset(); this.acfg = null; this.audioBackend = null;
    }
    this.core.hasVideo = !!vid && VIDEO_CODECS.has(vid.codec_id) && this.vState !== 'unsupported';
    if (!vid) { this.vState = 'none'; this.vMsg = m ? 'No video in this service' : ''; }
    else if (!VIDEO_CODECS.has(vid.codec_id)) { this.vState = 'unsupported'; this.vMsg = `${codecName(vid.codec_id)} video cannot be decoded in the browser`; this.core.hasVideo = false; }
    else if (typeof VideoDecoder !== 'function') {
      this.vState = 'unsupported';
      this.vMsg = (typeof isSecureContext === 'boolean' && !isSecureContext)
        ? 'Video needs a secure page (HTTPS or localhost): WebCodecs is not available here'
        : 'This browser has no WebCodecs video decoder';
      this.core.hasVideo = false;
    } else if (this.vState === 'none' || this.vState === 'idle' || prev?.video?.codec_id !== vid.codec_id) {
      this.vState = 'waiting'; this.vMsg = 'Waiting for a key frame';
      if (vid.codec_string) this._checkVideo(vid.codec_string);
    }
    if (!aud) { this.aState = this.asp.ctx ? 'none' : this.aState === 'off' ? 'off' : 'none'; this.aMsg = m ? 'No audio in this service' : ''; }
    else this._checkAudio(aud);
    this.core.hasAudio = !!aud && this.aState !== 'unsupported';
    this._emit();
  }

  async _checkVideo(codec) {
    const r = await VideoDecoder.isConfigSupported({ codec, optimizeForLatency: true, hardwareAcceleration: 'no-preference' }).catch(() => ({ supported: false }));
    if (!r.supported && this.media?.video) {
      this.vState = 'unsupported';
      this.vMsg = `This browser cannot decode ${codecName(this.media.video.codec_id)} (${codec})`;
      this.core.hasVideo = false;
      this._emit();
    }
  }

  _audioConfig(aud, f) {
    const sampleRate = f?.sampleRate || aud.sample_rate || 48000;
    const numberOfChannels = f?.channels || aud.channels || 2;
    switch (aud.codec_id) {
      case CODEC.AAC: {
        const h = f ? parseAdts(f.payload) : null;
        const codec = h ? `mp4a.40.${h.objectType}` : aud.codec_string || 'mp4a.40.2';
        return { codec, sampleRate: h?.sampleRate || sampleRate, numberOfChannels: h?.channels || numberOfChannels, adts: h };
      }
      case CODEC.OPUS: return { codec: 'opus', sampleRate: 48000, numberOfChannels };
      case CODEC.MPEG_AUDIO: {
        const h = f ? parseMpegAudio(f.payload) : null;
        const layer = h?.layer ?? (aud.codec_string === 'mp3' ? 3 : 2);
        const codec = layer === 3 ? 'mp3' : (h?.version ?? 1) === 1 ? 'mp4a.6B' : 'mp4a.69';
        return { codec, sampleRate: h?.sampleRate || sampleRate, numberOfChannels: h?.channels || numberOfChannels, layer, mpegVersion: h?.version ?? (aud.codec_string === 'mp4a.69' ? 2 : 1) };
      }
      default: return null;
    }
  }

  async _checkAudio(aud) {
    const name = aud.codec_id === CODEC.MPEG_AUDIO ? 'MPEG audio (MP2)' : codecName(aud.codec_id);
    const cfg = this._audioConfig(aud);
    if (!cfg) {
      this.aState = 'unsupported'; this.aMsg = `${name} audio is not supported in the browser: video only`; this.core.hasAudio = false;
      return this._emit();
    }
    const { adts, ...c } = cfg;
    let r = await audioSupport(c);
    if (this.destroyed || this.media?.audio !== aud) return;
    this.aacRaw = false;
    if (!r.supported && aud.codec_id === CODEC.AAC) {
      // some decoders take AAC only as raw frames with an AudioSpecificConfig (no ADTS)
      const rateIndex = Math.max(0, AAC_RATES.indexOf(c.sampleRate));
      const description = adtsToAsc({ objectType: +(c.codec.split('.')[2] || 2), rateIndex, channels: c.numberOfChannels });
      r = await audioSupport({ ...c, description });
      if (this.destroyed || this.media?.audio !== aud) return;
      this.aacRaw = !!r.supported;
    }
    // the audio output (AudioWorklet) and WebCodecs need a secure context: an
    // insecure page has no sound even for the software MP2 path
    const insecure = typeof isSecureContext === 'boolean' && !isSecureContext;
    if (!r.supported || insecure || !AudioStreamPlayer.supported) {
      this.aState = 'unsupported';
      this.aMsg = insecure ? 'Audio needs a secure page (HTTPS or localhost)'
        : !AudioStreamPlayer.supported ? 'This browser has no AudioWorklet: video only'
          : typeof AudioDecoder !== 'function' ? 'This browser has no WebCodecs audio decoder (software decoding covers MP2 only): video only'
            : `${name} audio is not supported by this browser: video only`;
      this.core.hasAudio = false;
    } else {
      this.audioBackend = r.backend;
      this.core.hasAudio = true;
      if (this.aState === 'unsupported' || this.aState === 'none') this.aState = this.asp.ctx ? 'starting' : 'off';
    }
    this._emit();
  }

  // ------------------------------------------------------------- audio output

  /** Start sound (call from a click / tap). */
  async enableAudio() {
    if (!AudioStreamPlayer.supported) {
      this.aState = 'unsupported'; this.aMsg = 'This browser has no AudioWorklet (needs a secure page): video only';
      return this._emit();
    }
    const first = !this.asp.ctx;
    await this.asp.start();      // creates and resumes the AudioContext inside the click (Safari)
    if (this.destroyed) return;
    if (first && this.aState !== 'unsupported') this.aState = 'starting';
    this._emit();
  }

  get audioEnabled() { return this.asp.running; }
  /** Volume 0..1 and mute (VideoPanel's `ham:volume`). They only set the output gain: the audio keeps running as the clock. */
  setVolume(volume, muted = false) { this.asp.volume = volume; this.asp.muted = muted; }

  /** Signal level for a meter (before the volume): 0..1 on a -60..0 dBFS scale. */
  level() { return this.audioEnabled ? this.asp.level() : 0; }
  /** The user's audio buffer target (40..3000 ms): the minimum; arrival jitter can raise it. */
  setAudioTarget(sec) { this.setBuffer('custom', sec); }

  setBuffer(mode, sec = 0.12) {
    const p = bufferPolicy(mode, sec);
    this.bufferMode = p.mode;
    this.audioTarget = p.audio;
    this.asp.adaptive = p.adaptive;
    this.asp.setTarget(p.audio);
    const delta = p.video - this.arrival.target;
    this.arrival.target = p.video;
    if (this.arrival.delay != null) this.arrival.delay += delta;
  }

  /** Drop the buffered audio (and its jitter history): the next audio prefills again. */
  _flushAudio() {
    this.asp.flush();
    this.audioArrivals.length = 0;
  }

  // ------------------------------------------------------------- input

  /** A parsed kind-1 message (with `gap`: messages missed before it). */
  video(f) {
    if (this.destroyed || !this._videoUsable()) return;
    const t = now();
    this.core.hasVideo = true;
    this.lastVideoAt = t;
    this.rates.video.add(f.payload.length);
    const r = this.core.video(f);
    if (r.action !== 'decode') return;
    // same-epoch drop: the server resumes on a key frame; restart the decoder there
    if (r.resync) this.skipToKey = true;
    if (r.timeline) this._newTimeline();
    for (const h of r.release) this._decodeAudio(h.f, h.ticks);
    if (this.core.hasAudio && this.asp.clock.running) this.arrival.align(this.asp.position(), t);
    this.arrival.arrive(r.decodeTicks, t);
    if (f.pcr != null && f.pts != null) this._ema('pcrLead', ((f.pts - f.pcr) / PTS_HZ) * 1000);

    // decoder: (re)configure on key frames; keep its queue short
    if (f.key && (r.timeline || this.skipToKey || !this.vdec || this.vdec.state !== 'configured')) {
      if (!this._configureVideo(f)) return;
      this.skipToKey = false;
    } else if (this.skipToKey || !this.vdec || this.vdec.state !== 'configured') {
      this.counters.skippedBacklog++;
      return;
    }
    if (document.hidden) { this.skipToKey = true; return; }
    // hold the AU encoded until shortly before it is due: the decoder then
    // keeps only a few frames (decoders have small frame pools), however
    // large the audio buffer is
    const server = f.recvUs != null ? this.serverClock?.toLocal(f.recvUs) ?? null : null;
    this.pendingVideo.push({ f, ticks: r.ticks, decodeTicks: r.decodeTicks, at: t, server });
    const span = (r.decodeTicks - this.pendingVideo[0].decodeTicks) / PTS_HZ;
    if (span > Math.max(4, this.audioTarget + 2) || this.pendingVideo.length > 600) {
      // the clock is not running (waiting for audio that never starts): start over at a key frame
      this.counters.skippedBacklog += this.pendingVideo.length;
      this.pendingVideo.length = 0;
      this.skipToKey = true;
      return;
    }
    this._feedVideo();
  }

  /** Decode the held AUs whose decode time is within DECODE_LEAD of the clock. */
  _feedVideo() {
    const q = this.pendingVideo;
    if (!q.length || !this.vdec || this.vdec.state !== 'configured') return;
    const pos = this.position();
    if (pos == null) return;
    const limit = pos + DECODE_LEAD * PTS_HZ;
    while (q.length && q[0].decodeTicks <= limit) {
      const it = q.shift(), f = it.f;
      if (this.feedSkipToKey && !f.key) { this.counters.skippedBacklog++; continue; }
      const pol = backlogPolicy(this.vdec.decodeQueueSize, { key: f.key, disposable: !f.key && isDisposable(f.codec, f.payload) });
      if (pol !== 'decode') {
        this.counters.skippedBacklog++;
        if (pol === 'skip-to-key') this.feedSkipToKey = true;
        continue;
      }
      if (f.key) this.feedSkipToKey = false;
      const ts = ticksToUs(it.ticks);
      this.videoArrivals.set(ts, { at: it.at, server: it.server });
      if (this.videoArrivals.size > 64) this.videoArrivals.delete(this.videoArrivals.keys().next().value);
      try {
        this.vdec.decode(new EncodedVideoChunk({ type: f.key ? 'key' : 'delta', timestamp: ts, data: f.payload }));
      } catch (err) {
        this._videoError(err);
        return;
      }
    }
  }

  _newTimeline() {
    for (const it of this.vq.clear()) it.frame.close();
    this.pendingVideo.length = 0;
    this.feedSkipToKey = false;
    this._flushAudio();
    this.arrival.reset();
    this.timelineAt = now();
    try { this.adec?.state === 'configured' && this.adec.reset(); } catch { /* closed */ }
    this.acfg = null;
    this.ema.avOffset = null;
  }

  _configureVideo(f) {
    const v = this.media?.video;
    const codec = v?.codec_string || videoCodecString(f.codec, f.payload) || GENERIC_VIDEO_CODEC[f.codec];
    if (!codec) return false;
    if (!this.vdec || this.vdec.state === 'closed') {
      this.vdec = new VideoDecoder({ output: (fr) => this._videoOut(fr), error: (e) => this._videoError(e) });
      this.vcfg = null;
    }
    this.pendingVideo.length = 0;     // older AUs cannot follow a decoder reset
    this.feedSkipToKey = false;
    try {
      if (this.vdec.state === 'configured') this.vdec.reset();
      this.vcfg = { codec, optimizeForLatency: true, hardwareAcceleration: 'no-preference' };
      this.vdec.configure(this.vcfg);
    } catch (err) {
      this._videoError(err);
      return false;
    }
    if (this.vState !== 'playing') { this.vState = 'starting'; this.vMsg = ''; this._emit(); }
    return true;
  }

  _videoError(err) {
    this.counters.decoderErrors++;
    console.warn('video decoder:', err);
    this.skipToKey = true;
    if (this.vdec && this.vdec.state !== 'closed') { try { this.vdec.close(); } catch { /* already closed */ } }
    this.vdec = null;
    if (err?.name === 'NotSupportedError') {
      this.vState = 'unsupported';
      this.vMsg = `This browser cannot decode ${codecName(this.media?.video?.codec_id)} (${this.vcfg?.codec})`;
      this.core.hasVideo = false;
    }
    this._emit();
  }

  _videoOut(frame) {
    const ticks = usToTicks(frame.timestamp);
    if (this.destroyed || (this.core.startTicks != null && ticks < this.core.startTicks - 1)) { frame.close(); return; }
    this.counters.decodedVideo++;
    const arr = this.videoArrivals.get(frame.timestamp);
    this.videoArrivals.delete(frame.timestamp);
    for (const it of this.vq.push({ ticks, frame, arrival: arr?.at ?? null, server: arr?.server ?? null })) it.frame.close();
    if (this.vState !== 'playing') { this.vState = 'playing'; this.vMsg = ''; this._emit(); }
  }

  /** A parsed kind-2 message. */
  audio(f) {
    if (this.destroyed) return;
    this.rates.audio.add(f.payload.length);
    if (!this.asp.ctx || this.aState === 'unsupported' || !this.core.hasAudio) return;
    const t = now();
    const dur = f.samples && f.sampleRate ? (f.samples * PTS_HZ) / f.sampleRate : 0;
    const r = this.core.audio(f, dur);
    if (r.timeline) this._newTimeline();
    // the jitter the buffer covers: measured on the encoded frame, as it arrives
    if (r.ticks != null) this.asp.noteArrival(r.ticks, t);
    for (const h of r.release) this._decodeAudio(h.f, h.ticks);
    if (r.action === 'decode') this._decodeAudio(f, r.ticks);
  }

  _decodeAudio(f, ticks) {
    const aud = this.media?.audio;
    if (!aud) return;
    const cfg = this._audioConfig(aud, f);
    if (!cfg) return;
    const format = c => JSON.stringify([c?.codec, c?.sampleRate, c?.numberOfChannels, c?.layer, c?.mpegVersion]);
    if (!this.adec || this.adec.state === 'closed' || !this.acfg || format(cfg) !== format(this.acfg)) {
      const { adts, ...c } = cfg;
      if (this.aacRaw && adts) c.description = adtsToAsc(adts);
      try {
        if (!this.adec || this.adec.state === 'closed') {
          this.adec = new AudioFrameDecoder({ output: (d) => this._audioOut(d), error: (e) => this._audioError(e) });
        }
        this.adec.configure(c, this.audioBackend ?? 'webcodecs');
        this.acfg = cfg;
      } catch (err) { return this._audioError(err); }
    }
    this.audioArrivals.push({ ticks, at: now(), server: f.recvUs != null ? this.serverClock?.toLocal(f.recvUs) ?? null : null });
    if (this.audioArrivals.length > 200) this.audioArrivals.splice(0, 100);
    if (this.adec.decodeQueueSize > 20) { this.counters.skippedBacklog++; return; }
    try {
      let data = f.payload;
      if (this.aacRaw && this.acfg?.adts) { const h = parseAdts(data); if (h) data = data.subarray(h.headerLength, h.frameLength); }
      this.adec.decode({ timestamp: ticksToUs(ticks), data });
    } catch (err) {
      if (this.adec?.backend === 'software' && this.acfg?.layer === 2) {
        // A damaged frame is not evidence that Layer II is unsupported. Reset
        // its synthesis state and let the normal timestamp gap fill cover it.
        this.counters.decoderErrors++; this.adec.reset(); this.acfg = null;
      } else this._audioError(err);
    }
  }

  _audioError(err) {
    console.warn('audio decoder:', err);
    if (this.adec && this.adec.state !== 'closed') { try { this.adec.close(); } catch { /* closed */ } }
    this.adec = null; this.acfg = null;
    this.counters.decoderErrors++;
    const aud = this.media?.audio;
    if (aud && (err?.name === 'NotSupportedError' || err?.name === 'EncodingError' || this.counters.audioDecoded === 0)) {
      this.aState = 'unsupported';
      this.aMsg = `${aud.codec_id === CODEC.MPEG_AUDIO ? 'MP2' : codecName(aud.codec_id)} audio cannot be decoded by this browser: video only`;
      this.core.hasAudio = false;
      this._emit();
    }
  }

  _audioOut(d) {
    const ticks = usToTicks(d.timestamp);
    if (this.destroyed || !this.asp.node || (this.core.startTicks != null && ticks < this.core.startTicks - 1)) {
      this.counters.staleAudio++;
      d.close();
      return;
    }
    this.counters.audioDecoded++;
    const n = d.numberOfFrames, ch = Math.min(2, d.numberOfChannels);
    const planes = [];
    for (let c = 0; c < ch; c++) {
      const p = new Float32Array(n);
      d.copyTo(p, { planeIndex: c, format: 'f32-planar' });
      planes.push(p);
    }
    const rate = d.sampleRate;
    d.close();
    this.asp.push(planes, { rate, ticks, arrival: false });   // arrival noted in audio()
    if (this.aState !== 'playing') { this.aState = 'playing'; this.aMsg = ''; this._emit(); }
  }

  // ------------------------------------------------------------- output

  /** The stream position to present at, or null to hold the picture. */
  position() {
    if (this.core.hasAudio && this.audioEnabled && this.asp.clock.running) { this.clockSource = 'audio'; return this.asp.position(); }
    // audio expected for this timeline but not playing yet: start the picture with the sound
    const waitAudio = this.audioEnabled && this.core.hasAudio && this.aState !== 'unsupported' && now() - this.timelineAt < Math.max(1, this.audioTarget + 1);
    if (waitAudio) { this.clockSource = 'waiting for audio'; return null; }
    this.clockSource = 'arrival';
    return this.arrival.ticksAt(now());
  }

  _render() {
    if (this.destroyed) return;
    this._raf = requestAnimationFrame(() => this._render());
    // audio waits for video key frames only while video can and does arrive
    this.core.hasVideo = this._videoUsable() && now() - Math.max(this.lastVideoAt, this.mediaAt) < 2;
    this._feedVideo();
    const pos = this.position();
    if (pos == null) return;
    const { show, dropped } = this.vq.pick(pos);
    for (const it of dropped) it.frame.close();
    if (!show) return;
    const fr = show.frame;
    const w = fr.displayWidth, h = fr.displayHeight;
    if (w !== this.size.w || h !== this.size.h) {
      this.canvas.width = w; this.canvas.height = h; this.size = { w, h };
      this._emit();
    }
    this.ctx2d.drawImage(fr, 0, 0, w, h);
    fr.close();
    // a reader of the shown picture (the TX preview reads the test pattern's clock code)
    if (this.onDraw) { try { this.onDraw(this.ctx2d, w, h); } catch { /* the reader's problem */ } }
    const t = now();
    if (this.clockSource === 'audio') this._ema('avOffset', (show.ticks - pos) / 90);
    if (show.arrival != null) this._ema('videoLatency', (t - show.arrival) * 1000);
    if (show.server != null) this._ema('videoServerLatency', (t - show.server) * 1000);
  }

  // ------------------------------------------------------------- stats

  stats() {
    this.rates.video.tick(); this.rates.audio.tick();
    const out = this.asp.stats();
    if (this.audioEnabled && this.asp.clock.running && this.audioArrivals.length) {
      const pos = this.asp.position();
      let e = null;
      for (const a of this.audioArrivals) { if (a.ticks <= pos) e = a; else break; }
      if (e) {
        const t = now(), late = (pos - e.ticks) / PTS_HZ;
        this._ema('audioLatency', (t - e.at - late) * 1000);
        if (e.server != null) this._ema('audioServerLatency', (t - e.server - late) * 1000);
      }
    }
    return {
      buffer: { mode: this.bufferMode, targetMs: (this.core.hasAudio && this.audioEnabled ? out.target : this.arrival.target) * 1000 },
      video: { state: this.vState, message: this.vMsg, codec: this.vcfg?.codec ?? this.media?.video?.codec_string ?? null,
        width: this.size.w, height: this.size.h, fps: this.rates.video.fps, bitrate: this.rates.video.bps,
        decoded: this.counters.decodedVideo, shown: this.vq.stats.shown, late: this.vq.stats.late, overflow: this.vq.stats.overflow,
        skipped: this.counters.skippedBacklog + this.core.stats.videoSkipped, queue: this.vdec?.decodeQueueSize ?? 0,
        discontinuities: this.core.stats.videoDiscontinuities },
      audio: { state: this.aState, message: this.aMsg, codec: this.acfg?.codec ?? this.media?.audio?.codec_string ?? null,
        bitrate: this.rates.audio.bps, enabled: this.audioEnabled, decoder: this.adec?.backend ?? this.audioBackend,
        fill: out.fill, target: out.target, minTarget: out.minTarget, jitter: out.jitter, ppm: out.ppm,
        underruns: out.underruns, drops: out.drops, gaps: this.core.stats.audioGaps, dropped: this.core.stats.audioDropped },
      sync: { clock: this.clockSource ?? '—', avOffsetMs: this.ema.avOffset, timelines: this.core.stats.timelines, jumps: this.core.stats.jumps,
        epoch: this.core.epoch, epochs: this.core.stats.epochs, videoDrops: this.core.stats.videoResyncs, stale: this.core.stats.stale },
      latency: { video: this.ema.videoLatency, audio: this.ema.audioLatency, videoServer: this.ema.videoServerLatency,
        audioServer: this.ema.audioServerLatency, pcrLead: this.ema.pcrLead },
      errors: this.counters.decoderErrors,
    };
  }

  /** Forget the stream (slot restarted, retuned). Keeps the audio output. */
  reset() {
    this.core.reset();
    for (const it of this.vq.clear()) it.frame.close();
    this.pendingVideo.length = 0;
    this._flushAudio();
    this.adec?.reset(); this.acfg = null;
    this.arrival.reset();
    this.skipToKey = true;
    this.ema.avOffset = null;
  }

  destroy() {
    this.destroyed = true;
    cancelAnimationFrame(this._raf);
    document.removeEventListener('visibilitychange', this._onVis);
    for (const it of this.vq.clear()) it.frame.close();
    for (const d of [this.vdec, this.adec]) { try { d && d.state !== 'closed' && d.close(); } catch { /* closed */ } }
    this.asp.close();
  }
}
