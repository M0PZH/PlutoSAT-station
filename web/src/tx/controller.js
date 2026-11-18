// The browser's DATV transmitter (docs/api.md section 7): the /ws/tx link,
// the sources and encoders, arming with the daemon's confirmation, PTT,
// off, heartbeats, the page-hide rule, and the store keys the TX widgets
// read. It lives in the Station (not in a widget), so a transmission
// survives switching views; the toolbar shows ON AIR and Off everywhere.
//
// Store keys:
//   tx0          the slot object (GET /api/tx/0, updated by tx.state / tx.config / tx.status)
//   txStatus     the newest tx.status (`_rx`: when it arrived, performance.now ms)
//   txPlan       the plan in force (tx.rate when this browser controls the slot, else the slot's)
//   txLink       {state, reason} of /ws/tx; txClient (tx.hello client id)
//   txMine       this browser's link is the controller
//   txArm        {nonce, summary, limits, expiresAt (performance.now ms: the local estimate;
//                the countdown is armSecondsLeft(txStatus, txArm))} after tx.armed, else null
//   txAlarm      {reason, text, previous, at} of the last watchdog / error / external stop (cleared on arm)
//   txPrefs      the source and encoder choices (kept in the browser)
//   txSource     {video, audio: 'off' | 'starting' | 'live' | 'error', message}
//   txLocal      encoder and uplink statistics (2 Hz)
//   txEncoders   which codecs this browser encodes {h264, h265, av1, opus, aac}, null until probed
//   txLatency    {preview, downlink}: LatencyStats summaries of the clock code read back
//   txBusy       the action in progress ('arm', 'on_air', 'release', 'off') or null
import { api, request } from '../api/rest.js';
import { toast } from 'hamui';
import { TxLink, UpSeq, UP_KIND, upMessage, streamDecl } from './uplink.js';
import { encoderSettings, RateController, reasonText, isAlarmReason, glassToAirMs } from './plan.js';
import { VideoCapture, AudioCapture } from './capture.js';
import { TxEncoder, probeEncoders } from './encoder.js';

const PREFS_KEY = 'plutosat-tx';
const DEFAULT_PREFS = {
  video: 'pattern', camera: '', audio: 'tone', mic: '', vcodec: 'h265', acodec: 'opus', channels: 1,
  resolution: 'auto', fps: 'auto', keyint: 'auto', rateScale: 1, ptt: 'toggle', preview: 'tx0', measure: true,
};
const MEDIA_STATES = new Set(['armed', 'on_air']);

function loadPrefs() {
  try { return { ...DEFAULT_PREFS, ...(JSON.parse(localStorage.getItem(PREFS_KEY)) || {}) }; } catch { return { ...DEFAULT_PREFS }; }
}

export class TxController {
  constructor(station) {
    this.station = station;
    this.store = station.store;
    this.store.set({
      tx0: null, txStatus: null, txPlan: null, txLink: { state: 'idle' }, txClient: null, txMine: false, txArm: null, txAlarm: null,
      txPrefs: loadPrefs(), txSource: { video: 'off', audio: 'off', message: '' }, txLocal: null, txEncoders: null,
      txLatency: { preview: null, downlink: null }, txBusy: null,
    });
    this.link = null;
    this.seq = new UpSeq();
    this.rc = new RateController();
    this.encoder = new TxEncoder({ onChunk: (c) => this._chunk(c) });
    this.encoder.addEventListener('description', () => this._declare().catch(() => {}));
    this.encoder.addEventListener('error', (e) => this._sourceError(`${e.detail.kind} encoder: ${e.detail.message}`));
    this.vcap = new VideoCapture({ onFrame: (f) => this.encoder.encodeVideo(f) });
    this.vcap.addEventListener('ended', () => { this._setSource({ video: 'off', message: 'The shared screen or camera ended' }); });
    this.acap = new AudioCapture({ onData: (d) => this.encoder.encodeAudio(d) });
    this.active = false;           // the TX view is shown
    this.settings = null;          // encoderSettings() in force
    this.sent = { video: 0, audio: 0, videoBytes: 0, audioBytes: 0, sendDrops: 0, skipToKey: false };
    this.waitKey = false;          // after dropping video for a full socket buffer: wait for a key frame
    this.rtt = null;
    this._timers = [];
    this._onHide = () => { if (document.visibilityState === 'hidden') this.pageGone(); };
    document.addEventListener('visibilitychange', this._onHide);
    addEventListener('pagehide', () => this.pageGone());
  }

  get state() { return this.store.state; }
  get txState() { return this.state.tx0?.state ?? 'off'; }
  get prefs() { return this.state.txPrefs; }

  // ---------------------------------------------------------------- REST state, /ws messages

  async load() {
    const s = await api.tx(0).catch(() => null);
    if (s) this._slot(s);
    return s;
  }

  _slot(s) {
    const patch = { tx0: s };
    if (s.status) patch.txStatus = s.status;
    if (!this.state.txMine && s.plan) patch.txPlan = s.plan;
    this.store.set(patch);
  }

  /** JSON from /ws (every client gets tx.state; tx.status when subscribed; tx.config). Returns true when handled. */
  onMessage(m) {
    switch (m.type) {
      case 'tx.state': this._state(m); return true;
      case 'tx.status': this._status(m); return true;
      case 'tx.config': this._config(m); return true;
      case 'tx.media': this.store.set({ txMedia0: m }); return true;
      default: return false;
    }
  }

  _state(m) {
    const prev = this.state.tx0 || { slot: 0, available: true };
    if (prev.state === m.state && prev.reason === m.reason && prev.controller === m.controller) return;
    this.store.set({ tx0: { ...prev, state: m.state, reason: m.reason, controller: m.controller }, txMine: m.controller != null && m.controller === this.state.txClient });
    if (m.state === 'off') {
      this.link?.stopHeartbeat();
      if (this.state.txArm) this.store.set({ txArm: null });
      if (m.previous && m.previous !== 'off' && isAlarmReason(m.reason)) this._alarm(m.reason, m.previous);
      // nothing to keep the sources and the uplink for once the view is gone
      if (!this.active) { this.stopSources(); this._disconnect(); for (const t of this._timers) clearInterval(t); this._timers = []; }
    } else if (m.state === 'on_air' && m.controller === this.state.txClient) {
      this.waitKey = false;
      this.encoder.requestKeyFrame();
    }
    if (m.reason === 'taken over' && prev.controller === this.state.txClient) this._alarm(m.reason, prev.state);
  }

  _status(m) {
    const tx0 = this.state.tx0;
    const patch = { txStatus: { ...m, _rx: performance.now() } };
    if (tx0 && (tx0.state !== m.state || tx0.controller !== m.controller)) {
      patch.tx0 = { ...tx0, state: m.state, controller: m.controller, reason: m.reason };
      patch.txMine = m.controller != null && m.controller === this.state.txClient;
    }
    this.store.set(patch);
  }

  _config(m) {
    const tx0 = this.state.tx0 || { slot: 0, available: true };
    const patch = { tx0: { ...tx0, config: m.config, plan: m.plan } };
    if (!this.state.txMine && m.plan) patch.txPlan = m.plan;
    this.store.set(patch);
    if (!this.state.txMine && m.plan) this._planChanged(m.plan);
  }

  _alarm(reason, previous) {
    const text = reasonText(reason);
    this.store.set({ txAlarm: { reason, text, previous, at: Date.now() } });
    toast({ title: previous === 'on_air' ? 'Transmission stopped' : 'Transmitter off', body: text, tone: 'error', timeout: 10000 });
  }

  dismissAlarm() { this.store.set({ txAlarm: null }); }

  // ---------------------------------------------------------------- view lifecycle

  /** The TX view is shown (admins): the uplink, the status stream. */
  enter() {
    if (this.active) return;
    this.active = true;
    this._release = this.station.want(['tx0.status']);
    this.load();
    if (this.state.role === 'admin') this._connect();
    this._ensureCodecs();
    this._timers.push(setInterval(() => this._tick(), 500));
    this._timers.push(setInterval(() => this._ping(), 5000));
  }

  /** The view is left: off-air sources stop and the uplink closes; a transmission goes on (the toolbar has Off). */
  leave() {
    if (!this.active) return;
    this.active = false;
    this._release?.();
    this._release = null;
    for (const t of this._timers) clearInterval(t);
    this._timers = [];
    if (!(this.state.txMine && MEDIA_STATES.has(this.txState))) {
      this.stopSources();
      this._disconnect();
    } else {
      // keep the statistics and the rate control running while transmitting
      this._timers.push(setInterval(() => this._tick(), 500));
    }
  }

  _connect() {
    if (this.link) { this.link.connect(); return; }
    const link = new TxLink({ url: '/ws/tx' });
    this.link = link;
    link.addEventListener('link', (e) => this.store.set({ txLink: { state: e.detail.state, reason: e.detail.reason ?? '' } }));
    link.addEventListener('open', (e) => {
      const h = e.detail;
      this.store.set({ txClient: h.client });
      if (h.slot) this._slot(h.slot);
      this.store.set({ txMine: h.slot?.controller != null && h.slot.controller === h.client });
      this._ping();
    });
    link.addEventListener('close', () => {
      this.store.set({ txMine: false, txArm: null });
    });
    link.addEventListener('status', (e) => this._status(e.detail));
    link.addEventListener('state', (e) => this._state(e.detail));
    link.addEventListener('config', (e) => this._config(e.detail));
    link.addEventListener('rate', (e) => { const { type, ...p } = e.detail; this.store.set({ txPlan: p }); this._planChanged(p); });
    link.addEventListener('keyframe', () => this.encoder.requestKeyFrame());
    link.addEventListener('error', (e) => {
      const m = e.detail;
      if (m.code === 'not_controller' && !MEDIA_STATES.has(this.txState)) return;
      console.warn('plutosatd /ws/tx:', m.message);
    });
    link.connect();
  }

  _disconnect() {
    if (!this.link) return;
    this.link.close();
    this.link = null;
    this.store.set({ txLink: { state: 'closed' }, txMine: false, txClient: null });
  }

  async _ping() {
    if (!this.link?.isOpen) return;
    try { await this.link.request('ping'); this.rtt = this.link.stats.lastPongRtt; } catch { /* the link state shows it */ }
  }

  // ---------------------------------------------------------------- preferences, sources, encoders

  /** Probe the encoders once; a preferred codec this browser cannot encode falls back to one it can. */
  _ensureCodecs() {
    this._probe ??= probeEncoders().catch(() => ({})).then((enc) => {
      this.store.set({ txEncoders: enc });
      const p = this.prefs, patch = {};
      if (enc[p.vcodec] === false) { const v = ['h265', 'h264', 'av1'].find((c) => enc[c]); if (v) patch.vcodec = v; }
      if (p.acodec !== 'none' && enc[p.acodec] === false) patch.acodec = enc.opus ? 'opus' : enc.aac ? 'aac' : 'none';
      if (Object.keys(patch).length) this._savePrefs({ ...p, ...patch });
      return enc;
    });
    return this._probe;
  }

  _savePrefs(p) {
    this.store.set({ txPrefs: p });
    try { localStorage.setItem(PREFS_KEY, JSON.stringify(p)); } catch { /* private mode */ }
  }

  setPrefs(patch) {
    const old = this.prefs;
    const p = { ...old, ...patch };
    this._savePrefs(p);
    if (!this.sourcesLive) return Promise.resolve();
    const vChanged = ['video', 'camera'].some((k) => p[k] !== old[k]);
    const encChanged = ['vcodec', 'resolution', 'fps', 'keyint'].some((k) => p[k] !== old[k]);
    const aChanged = ['audio', 'mic', 'acodec', 'channels'].some((k) => p[k] !== old[k]);
    const jobs = [];
    if (vChanged) jobs.push(this._startVideo());
    else if (encChanged) jobs.push(this._configureVideo());
    if (aChanged) jobs.push(this._startAudio());
    if (p.rateScale !== old.rateScale) { this.rc.setTarget(this._videoTarget()); this.rc.current = 0; }
    return Promise.all(jobs).then(() => (encChanged || aChanged ? this._declare() : null)).catch((e) => this._sourceError(e.message));
  }

  get sourcesLive() { return this.state.txSource.video === 'live' || this.state.txSource.audio === 'live'; }

  _setSource(patch) { this.store.set({ txSource: { ...this.state.txSource, ...patch } }); }

  _sourceError(message) {
    this._setSource({ message });
    toast({ title: 'Transmit source', body: message, tone: 'error', timeout: 8000 });
  }

  _settings() {
    const plan = this.state.txPlan ?? this.state.tx0?.plan;
    const p = this.prefs;
    return encoderSettings(plan, { resolution: p.resolution, fps: p.fps, keyintS: p.keyint, rateScale: p.rateScale });
  }

  _videoTarget() { return this._settings().videoBps; }

  /** Start the picture and the sound with the encoders (from a click: camera, screen and microphone ask for permission). */
  async startSources() {
    await this._ensureCodecs();
    const errs = [];
    await this._startVideo().catch((e) => errs.push(e.message));
    await this._startAudio().catch((e) => errs.push(e.message));
    await this._declare().catch(() => {});
    if (errs.length) this._sourceError(errs.join('; '));
    else this._setSource({ message: '' });
  }

  async _startVideo() {
    const p = this.prefs;
    this._setSource({ video: 'starting' });
    try {
      const s = this._settings();
      await this._configureVideo(s);
      await this.vcap.start(p.video, { width: s.width, height: s.height, fps: s.fps, deviceId: p.camera || undefined, callsign: this.state.tx0?.config?.callsign });
      this._setSource({ video: 'live' });
    } catch (e) {
      this._setSource({ video: 'error' });
      throw new Error(e.name === 'NotAllowedError' ? `${p.video === 'screen' ? 'Screen sharing' : 'The camera'} was not allowed` : e.message);
    }
  }

  async _configureVideo(s = this._settings()) {
    this.settings = s;
    this.rc.reset();
    this.encoder.skip = 1;
    this.rc.setTarget(s.videoBps);
    const cfg = await this.encoder.configureVideo(this.prefs.vcodec, s);
    this.rc.current = cfg.bitrate;
    this.vcap.setFormat(s);
    return cfg;
  }

  async _startAudio() {
    const p = this.prefs;
    if (p.acodec === 'none') { await this.acap.stop(); this.encoder.closeAudio(); this._setSource({ audio: 'off' }); return; }
    this._setSource({ audio: 'starting' });
    try {
      const s = this._settings();
      await this.encoder.configureAudio(p.acodec, s, p.channels);
      await this.acap.start(p.audio, { channels: p.channels, deviceId: p.mic || undefined });
      this._setSource({ audio: 'live' });
    } catch (e) {
      this._setSource({ audio: 'error' });
      throw new Error(e.name === 'NotAllowedError' ? 'The microphone was not allowed' : e.message);
    }
  }

  stopSources() {
    this.vcap.stop();
    this.acap.stop();
    this.encoder.close();
    this._setSource({ video: 'off', audio: 'off' });
  }

  /** A new plan (tx.rate, or tx.config when not controlling): new targets; a new picture size or rate reconfigures. */
  _planChanged() {
    if (!this.sourcesLive) return;
    const s = this._settings(), o = this.settings;
    this.rc.setTarget(s.videoBps);
    if (o && (s.width !== o.width || s.height !== o.height || s.fps !== o.fps || s.keyintFrames !== o.keyintFrames)) {
      this._configureVideo(s).catch((e) => this._sourceError(e.message));
    } else this.settings = s;
    if (o && this.encoder.acfg && Math.abs((this.encoder.acfg.bitrate ?? 0) - s.audioBps) > 500) {
      this._startAudio().catch((e) => this._sourceError(e.message));
    }
  }

  /** tx.stream: the codecs the encoders make (before arming, or as the controller). */
  async _declare() {
    if (!this.link?.isOpen) return;
    const ctl = this.state.tx0?.controller;
    if (ctl != null && ctl !== this.state.txClient) return;
    const e = this.encoder;
    const msg = streamDecl({
      video: e.vcodec ? { codec: e.vcodec, description: e.vdesc } : null,
      audio: e.acodec ? { codec: e.acodec, sampleRate: e.acfg?.sampleRate, channels: e.acfg?.numberOfChannels, description: e.adesc } : null,
    });
    const { type, ...body } = msg;
    await this.link.request(type, body);
  }

  // ---------------------------------------------------------------- media out

  _chunk(c) {
    const kind = c.kind === 'video' ? UP_KIND.VIDEO : UP_KIND.AUDIO;
    // video goes up while armed too: the station measures the encoder's key
    // frames (auto key-frame buffer, api.md 7.4) before the first transmission
    const live = this.txState === 'on_air' || (this.txState === 'armed' && kind === UP_KIND.VIDEO);
    if (!(this.state.txMine && live && this.link?.isOpen)) return;
    if (kind === UP_KIND.VIDEO) {
      // a full socket buffer (the uplink is slower than the stream): drop video, not sound, and wait for a key frame
      const cap = this.state.txPlan?.ts_capacity_bps ?? 1e6;
      if (this.link.buffered > Math.max(64 * 1024, cap / 8 * 0.5)) { this.sent.sendDrops++; this.waitKey = true; this.encoder.requestKeyFrame(); return; }
      if (this.waitKey && !c.key) return;
      this.waitKey = false;
    }
    const msg = upMessage(kind, { seq: this.seq.next(kind), timestampUs: c.timestampUs, durationUs: c.durationUs, key: c.key, codec: c.codec }, c.data);
    this.link.sendBinary(msg);
    if (kind === UP_KIND.VIDEO) { this.sent.video++; this.sent.videoBytes += c.data.byteLength; this.rc.noteOutput(c.data.byteLength, performance.now() / 1000); }
    else { this.sent.audio++; this.sent.audioBytes += c.data.byteLength; }
  }

  _tick() {
    const t = performance.now() / 1000;
    if (this.sourcesLive && this.txState === 'on_air' && this.state.txMine) {
      const r = this.rc.update(this.state.txStatus, t);
      if (r) this.encoder.setVideoBitrate(r);
      this.encoder.skip = this.rc.skip;
    }
    const st = this.state.txStatus;
    const enc = this.encoder.stats();
    const plan = this.state.txPlan;
    this.store.set({
      txLocal: {
        enc, sent: { ...this.sent }, buffered: this.link?.buffered ?? 0, rtt: this.rtt, heartbeats: this.link?.stats.heartbeats ?? 0,
        capture: { ...this.vcap.stats, kind: this.vcap.kind, fps: this.vcap.fps, width: this.vcap.width, height: this.vcap.height },
        audioLevel: this.acap.level(), audioKind: this.acap.kind, rateFactor: this.rc.factor, rateReason: this.rc.reason, rateTarget: this.rc.target,
        glassToAir: glassToAirMs({ encodeMs: enc.encodeMs != null ? enc.encodeMs + (this.vcap.stats.captureAgeMs ?? 0) : null, rttMs: this.rtt,
          bufferedBytes: this.link?.buffered ?? 0, uplinkBps: plan?.ts_capacity_bps, daemonToAirMs: st?.latency?.daemon_to_air_ms,
          auBytes: enc.deltaBytes, capacityBps: plan?.ts_capacity_bps }),
      },
    });
  }

  // ---------------------------------------------------------------- arm, on air, release, off

  async _do(name, fn) {
    this.store.set({ txBusy: name });
    try { return await fn(); } finally { if (this.state.txBusy === name) this.store.set({ txBusy: null }); }
  }

  /** Arm: sources and encoders running, tx.stream, tx.arm. Resolves with the confirmation (nonce, summary). */
  arm({ force = false } = {}) {
    return this._do('arm', async () => {
      if (!this.link?.isOpen) throw new Error('The uplink (/ws/tx) is not connected');
      this.store.set({ txAlarm: null });
      const carrierOnly = !!this.state.tx0?.config?.carrier_only;
      if (!carrierOnly && !this.sourcesLive) await this.startSources();
      if (!carrierOnly) await this._declare();
      const r = await this.link.request('tx.arm', force ? { force: true } : {});
      this.link.startHeartbeat();
      // the band the daemon checked (tx.armed summary, 1.4), else the slot's limits
      const s = r.summary || {};
      const limits = s.band_min_hz != null ? { ...this.state.tx0?.limits, band_min_hz: s.band_min_hz, band_max_hz: s.band_max_hz } : this.state.tx0?.limits;
      const arm = { nonce: r.nonce, summary: r.summary, limits, expiresIn: r.expires_in, expiresAt: performance.now() + (r.expires_in ?? 120) * 1000 };
      this.store.set({ txArm: arm, txMine: true });
      return arm;
    });
  }

  /** The confirmed step: on air with the nonce of tx.armed. */
  onAir() {
    return this._do('on_air', async () => {
      const a = this.state.txArm;
      if (!a) throw new Error('Arm first');
      this.waitKey = false;
      this.encoder.requestKeyFrame();
      await this.link.request('tx.on_air', { confirm: a.nonce });
    });
  }

  /** PTT up: back to armed (the arm timeout starts again). */
  release() {
    return this._do('release', async () => {
      await this.link.request('tx.release');
      const a = this.state.txArm;
      if (a) this.store.set({ txArm: { ...a, expiresAt: performance.now() + (a.expiresIn ?? 120) * 1000 } });
    });
  }

  /**
   * Off: over the uplink when this browser controls the slot, and the
   * REST emergency off in any case (works without the uplink, for any admin).
   */
  off() {
    return this._do('off', async () => {
      this.store.set({ txArm: null });
      const viaLink = this.link?.isOpen && this.state.txMine ? this.link.request('tx.off').catch(() => null) : null;
      const viaRest = request('POST', '/api/tx/0/off').then((s) => { if (s) this._slot(s); }).catch((e) => { if (!viaLink) throw e; });
      await Promise.all([viaLink, viaRest]);
      this.link?.stopHeartbeat();
    });
  }

  /** The page is hidden or unloaded: off (the heartbeat would stop anyway; do not leave a carrier behind). */
  pageGone() {
    if (!(this.state.txMine && MEDIA_STATES.has(this.txState))) return;
    this.link?.send({ type: 'tx.off' });
    try { navigator.sendBeacon?.('/api/tx/0/off', ''); } catch { /* best effort: the closing socket stops it too */ }
    this.link?.stopHeartbeat();
    this.store.set({ txArm: null, txAlarm: { reason: 'page hidden', text: reasonText('page hidden'), previous: this.txState, at: Date.now() } });
  }

  /** PUT /api/tx/0/config (admin). */
  async configure(patch) {
    const s = await api.setTx(0, patch);
    this._slot(s);
    if (!this.state.txMine && s.plan) this._planChanged(s.plan);
    return s;
  }

  /** Latency of the clock code read back from a preview ('preview' = tx0, 'downlink' = rx0). */
  setLatency(which, summary) { this.store.set({ txLatency: { ...this.state.txLatency, [which]: summary } }); }
}
