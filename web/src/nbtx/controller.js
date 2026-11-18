// The browser's narrowband transmitter (docs/api.md section 8): the
// /ws/nbtx link, arming with the daemon's confirmation, PTT, off,
// heartbeats, the page-hide rule, the microphone (SSB), CW text, the FT8 /
// FT4 messages and the QSO helper. It lives in the Station (not in a
// widget), so a transmission survives switching views.
//
// Store keys:
//   nbtx         the object of GET /api/nbtx (updated by nbtx.state / nbtx.config / nbtx.status)
//   nbtxStatus   the newest nbtx.status
//   nbtxLink     {state, reason} of /ws/nbtx; nbtxClient (nbtx.hello client id)
//   nbtxMine     this browser's link is the controller
//   nbtxArm      {nonce, summary, expiresAt} after nbtx.armed, else null
//   nbtxAlarm    {reason, text, previous, at} of the last watchdog / external stop
//   nbtxBusy     the action in progress ('arm', 'on_air', 'release', 'off') or null
//   nbtxMic      {state: 'off' | 'starting' | 'live' | 'error', message, level (0..1), blocks}
//   nbtxPrefs    {ptt: 'toggle' | 'hold', mic, myGrid, autoSeq, followRx, rade} (kept in the browser)
//   nbtxRade     {state: 'off' | 'loading' | 'ready' | 'error', message, frames} (RADE digital voice)
//
// RADE V1 (FreeDV digital voice) is the daemon's USB with this browser's
// RADE encoder (src/nb/rade-tx.js) in place of the microphone audio: the
// microphone at 48 kHz into the encoder, its 12 kHz modem audio up as kind
// 18 (bursts of 120 ms; the daemon's buffer is 200 ms), and at PTT release
// the end-of-over frame is sent and played out before the release.
//   nbtxFt8      {qso: Qso fields, log: [{at, dir: 'tx' | 'rx', slot, text}]} (the QSO panel)
import { request } from '../api/rest.js';
import { toast } from 'hamui';
import { TxLink } from '../tx/uplink.js';
import { MicCapture, micMessage } from './mic.js';
import { RadeTxEncoder } from '../nb/rade-tx.js';
import { Qso, slotParity } from './ft8qso.js';
import { reasonText, isAlarmReason, uplinkForIf, DEFAULT_XPDR } from './plan.js';

const PREFS_KEY = 'plutosat-nbtx';
const DEFAULT_PREFS = { ptt: 'toggle', mic: '', myGrid: '', autoSeq: true, followRx: true, rade: false };
const LIVE = new Set(['armed', 'on_air']);
const LOG_MAX = 200;

function loadPrefs() {
  try { return { ...DEFAULT_PREFS, ...(JSON.parse(localStorage.getItem(PREFS_KEY)) || {}) }; } catch { return { ...DEFAULT_PREFS }; }
}

export class NbTxController {
  constructor(station) {
    this.station = station;
    this.store = station.store;
    this.store.set({
      nbtx: null, nbtxStatus: null, nbtxLink: { state: 'idle' }, nbtxClient: null, nbtxMine: false, nbtxArm: null, nbtxAlarm: null,
      nbtxBusy: null, nbtxMic: { state: 'off', message: '', level: 0, blocks: 0 }, nbtxPrefs: loadPrefs(), nbtxFt8: { log: [] },
      nbtxRade: { state: 'off', message: '', frames: 0 },
    });
    this.rade = null;              // the RadeTxEncoder while RADE is the mode
    this._radeChain = Promise.resolve();
    this._radeOn = false;          // feeding the encoder (on air)
    this.micSeq = 0;
    this.link = null;
    this.active = false;
    this.mic = new MicCapture({ onBlock: (b) => this._micBlock(b), onRaw: (x) => this._micRaw(x) });
    const p = this.prefs;
    this.qso = new Qso({ myCall: this.state.myCall || '', myGrid: p.myGrid || '' });
    this._timers = [];
    this._onHide = () => { if (document.visibilityState === 'hidden') this.pageGone(); };
    document.addEventListener('visibilitychange', this._onHide);
    addEventListener('pagehide', () => this.pageGone());
    this._offDecodes = this.store.on?.('ft8.decodes', (d) => this._decodes(d)) ?? null;
  }

  get state() { return this.store.state; }
  get txState() { return this.state.nbtx?.state ?? 'off'; }
  get prefs() { return this.state.nbtxPrefs; }
  get config() { return this.state.nbtx?.config ?? null; }
  /** RADE is the mode (the daemon's USB with the RADE encoder). */
  get radeMode() { return !!this.prefs.rade && this.config?.mode === 'usb'; }
  get voiceMode() { return ['usb', 'lsb'].includes(this.config?.mode); }

  setPrefs(patch) {
    const p = { ...this.prefs, ...patch };
    this.store.set({ nbtxPrefs: p });
    try { localStorage.setItem(PREFS_KEY, JSON.stringify(p)); } catch { /* private mode */ }
    if ('myGrid' in patch) { this.qso.myGrid = (p.myGrid || '').toUpperCase(); this._qsoChanged(); }
  }

  // ---------------------------------------------------------------- REST state, /ws messages

  async load() {
    const s = await request('GET', '/api/nbtx').catch(() => null);
    if (s) this._obj(s);
    return s;
  }

  _obj(s) {
    const patch = { nbtx: { ...this.state.nbtx, ...s } };
    if (s.status) patch.nbtxStatus = s.status;
    this.store.set(patch);
  }

  /** JSON from /ws (every client gets nbtx.state and nbtx.config). Returns true when handled. */
  onMessage(m) {
    switch (m.type) {
      case 'nbtx.state': this._state(m); return true;
      case 'nbtx.config': this._config(m); return true;
      default: return false;
    }
  }

  _state(m) {
    const prev = this.state.nbtx || { available: true };
    if (prev.state === m.state && prev.reason === m.reason && prev.controller === m.controller) return;
    this.store.set({ nbtx: { ...prev, state: m.state, reason: m.reason, controller: m.controller }, nbtxMine: m.controller != null && m.controller === this.state.nbtxClient });
    if (m.state === 'off') {
      this.link?.stopHeartbeat();
      if (this.state.nbtxArm) this.store.set({ nbtxArm: null });
      this.stopMic();
      if (m.previous && m.previous !== 'off' && isAlarmReason(m.reason)) this._alarm(m.reason, m.previous);
      if (!this.active) this._disconnect();
    }
    if (m.reason === 'taken over' && prev.controller === this.state.nbtxClient) this._alarm(m.reason, prev.state);
  }

  _status(m) {
    const o = this.state.nbtx;
    const patch = { nbtxStatus: m };
    if (o && (o.state !== m.state || o.controller !== m.controller)) {
      patch.nbtx = { ...o, state: m.state, controller: m.controller, reason: m.reason };
      patch.nbtxMine = m.controller != null && m.controller === this.state.nbtxClient;
    }
    this.store.set(patch);
  }

  _config(m) {
    this.store.set({ nbtx: { ...(this.state.nbtx || { available: true }), config: m.config, rf_range_hz: m.rf_range_hz } });
    this.qso.period = m.config?.mode === 'ft4' ? 7.5 : 15;
  }

  _alarm(reason, previous) {
    const text = reasonText(reason);
    this.store.set({ nbtxAlarm: { reason, text, previous, at: Date.now() } });
    toast({ title: previous === 'on_air' ? 'Transmission stopped' : 'Transmitter off', body: text, tone: 'error', timeout: 10000 });
  }

  dismissAlarm() { this.store.set({ nbtxAlarm: null }); }

  // ---------------------------------------------------------------- view lifecycle

  /** The NB TX view is shown (admins): the uplink. */
  enter() {
    if (this.active) return;
    this.active = true;
    this.load();
    if (this.state.role === 'admin') this._connect();
    this._timers.push(setInterval(() => this._tick(), 250));
  }

  /** The view is left: the uplink closes unless this browser is transmitting. */
  leave() {
    if (!this.active) return;
    this.active = false;
    if (!(this.state.nbtxMine && LIVE.has(this.txState))) {
      for (const t of this._timers) clearInterval(t);
      this._timers = [];
      this._disconnect();
    }
  }

  _connect() {
    if (this.link) { this.link.connect(); return; }
    const link = new TxLink({ url: '/ws/nbtx', prefix: 'nbtx' });
    this.link = link;
    link.addEventListener('link', (e) => this.store.set({ nbtxLink: { state: e.detail.state, reason: e.detail.reason ?? '' } }));
    link.addEventListener('open', (e) => {
      const h = e.detail;
      this.store.set({ nbtxClient: h.client });
      if (h.nbtx) this._obj(h.nbtx);
      this.store.set({ nbtxMine: h.nbtx?.controller != null && h.nbtx.controller === h.client });
    });
    link.addEventListener('close', () => this.store.set({ nbtxMine: false, nbtxArm: null }));
    link.addEventListener('status', (e) => this._status(e.detail));
    link.addEventListener('state', (e) => this._state(e.detail));
    link.addEventListener('config', (e) => this._config(e.detail));
    link.addEventListener('message', (e) => this._event(e.detail));
    link.addEventListener('error', (e) => console.warn('plutosatd /ws/nbtx:', e.detail.message));
    link.connect();
  }

  _disconnect() {
    if (!this.link) return;
    this.link.close();
    this.link = null;
    this.store.set({ nbtxLink: { state: 'closed' }, nbtxMine: false, nbtxClient: null });
  }

  _tick() {
    const m = this.state.nbtxMic;
    if (m.state === 'live') this.store.set({ nbtxMic: { ...m, level: this.mic.level(), blocks: this.mic.blocks } });
  }

  // ---------------------------------------------------------------- arm, on air, release, off

  async _do(name, fn) {
    this.store.set({ nbtxBusy: name });
    try { return await fn(); } finally { if (this.state.nbtxBusy === name) this.store.set({ nbtxBusy: null }); }
  }

  /** Arm (the microphone first in SSB: its permission prompt comes now, not at PTT). */
  arm({ force = false } = {}) {
    return this._do('arm', async () => {
      if (!this.link?.isOpen) throw new Error('The uplink (/ws/nbtx) is not connected');
      this.store.set({ nbtxAlarm: null });
      if (this.voiceMode) await this.startMic();
      const r = await this.link.request('nbtx.arm', force ? { force: true } : {});
      this.link.startHeartbeat();
      const arm = { nonce: r.nonce, summary: r.summary, expiresIn: r.expires_in, expiresAt: performance.now() + (r.expires_in ?? 120) * 1000 };
      this.store.set({ nbtxArm: arm, nbtxMine: true });
      return arm;
    });
  }

  onAir() {
    return this._do('on_air', async () => {
      const a = this.state.nbtxArm;
      if (!a) throw new Error('Arm first');
      if (this.voiceMode) await this.startMic();
      if (this.radeMode) await this._radeStart();
      await this.link.request('nbtx.on_air', { confirm: a.nonce });
      this._radeOn = this.radeMode;
    });
  }

  release() {
    return this._do('release', async () => {
      if (this._radeOn) await this._radeEnd();
      await this.link.request('nbtx.release');
      const a = this.state.nbtxArm;
      if (a) this.store.set({ nbtxArm: { ...a, expiresAt: performance.now() + (a.expiresIn ?? 120) * 1000 } });
    });
  }

  /** Off over the uplink when this browser controls it, and the REST emergency off in any case. */
  off() {
    return this._do('off', async () => {
      this.store.set({ nbtxArm: null });
      const viaLink = this.link?.isOpen && this.state.nbtxMine ? this.link.request('nbtx.off').catch(() => null) : null;
      const viaRest = request('POST', '/api/nbtx/off').then((s) => { if (s) this._obj(s); }).catch((e) => { if (!viaLink) throw e; });
      await Promise.all([viaLink, viaRest]);
      this.link?.stopHeartbeat();
      this.stopMic();
    });
  }

  // ---------------------------------------------------------------- RADE

  /** Choose RADE or plain USB / another mode (`panelMode` of plan.js). */
  async setPanelMode(mode, patch) {
    this.setPrefs({ rade: mode === 'rade' });
    if (mode !== 'rade') this._radeClose();
    return this.configure(patch);
  }

  async _radeStart() {
    if (!this.rade) {
      this.store.set({ nbtxRade: { state: 'loading', message: '', frames: 0 } });
      try {
        this.rade = new RadeTxEncoder({ inputRate: 48000, outputRate: 12000 });
        await this.rade.ready;
      } catch (e) {
        this._radeClose();
        const message = /fetch|404|wasm|module/i.test(e.message) ? `the RADE module is missing (npm run wasm:rade): ${e.message}` : e.message;
        this.store.set({ nbtxRade: { state: 'error', message, frames: 0 } });
        throw new Error(`RADE: ${message}`);
      }
      this.store.set({ nbtxRade: { state: 'ready', message: '', frames: 0 } });
    }
    this._radeChain = Promise.resolve();
  }

  _radeClose() {
    this._radeOn = false;
    this.rade?.close();
    this.rade = null;
    this.store.set({ nbtxRade: { state: 'off', message: '', frames: 0 } });
  }

  _micRaw(speech) {
    if (!(this._radeOn && this.rade && this.state.nbtxMine && this.txState === 'on_air')) return;
    const enc = this.rade;
    this._radeChain = this._radeChain.then(() => enc.encode(speech)).then((m) => this._sendModem(m)).catch((e) => {
      this.store.set({ nbtxRade: { ...this.state.nbtxRade, state: 'error', message: e.message } });
    });
  }

  _sendModem(m) {
    if (!m || !m.length || !this.link?.isOpen) return 0;
    this.link.sendBinary(micMessage(this.micSeq++, performance.timeOrigin * 1000 + performance.now() * 1000, m));
    const r = this.state.nbtxRade;
    this.store.set({ nbtxRade: { ...r, frames: r.frames + Math.round(m.length / 1440) } });
    return m.length;
  }

  /** End of over: the last frame and the end-of-over frame, then wait until they have been sent on air. */
  async _radeEnd() {
    this._radeOn = false;
    const enc = this.rade;
    if (!enc) return;
    let n = 0;
    try {
      await this._radeChain;
      n = this._sendModem(await enc.end());
    } catch { /* the release goes on */ }
    // the daemon's buffer and this tail: unkey only when they are out
    const buf = this.config?.mic_buffer_ms ?? 200;
    await new Promise((r) => setTimeout(r, (n / 12000) * 1000 + buf + 150));
  }

  pageGone() {
    if (!(this.state.nbtxMine && LIVE.has(this.txState))) return;
    this.link?.send({ type: 'nbtx.off' });
    try { navigator.sendBeacon?.('/api/nbtx/off', ''); } catch { /* best effort */ }
    this.link?.stopHeartbeat();
    this.stopMic();
    this.store.set({ nbtxArm: null, nbtxAlarm: { reason: 'page hidden', text: reasonText('page hidden'), previous: this.txState, at: Date.now() } });
  }

  /** PUT /api/nbtx/config (admin). */
  async configure(patch) {
    const s = await request('PUT', '/api/nbtx/config', patch);
    this._obj(s);
    if (patch.mode) this.qso.period = patch.mode === 'ft4' ? 7.5 : 15;
    return s;
  }

  /** The uplink dial that puts the signal on the receiver's dial (TX follows RX). */
  dialFromReceiver() {
    const s = this.state;
    const w = s.nbWant;
    if (!w?.freq_hz) return null;
    const xpdr = s.nbtx?.limits?.xpdr_offset_hz ?? DEFAULT_XPDR;
    return Math.round(uplinkForIf(w.freq_hz, s.lnbLo, xpdr));
  }

  // ---------------------------------------------------------------- microphone

  async startMic() {
    if (this.mic.running && !!this.mic.raw === this.radeMode) return;
    this.store.set({ nbtxMic: { ...this.state.nbtxMic, state: 'starting', message: '' } });
    try {
      await this.mic.start({ deviceId: this.prefs.mic || undefined, raw: this.radeMode });
      this.store.set({ nbtxMic: { state: 'live', message: '', level: 0, blocks: 0 } });
    } catch (e) {
      const message = e.name === 'NotAllowedError' ? 'The microphone was not allowed' : e.message;
      this.store.set({ nbtxMic: { state: 'error', message, level: 0, blocks: 0 } });
      throw new Error(message);
    }
  }

  stopMic() {
    this.mic.stop();
    this._radeOn = false;
    this.store.set({ nbtxMic: { state: 'off', message: '', level: 0, blocks: 0 } });
  }

  _micBlock(samples) {
    if (!(this.state.nbtxMine && this.txState === 'on_air' && this.link?.isOpen)) return;
    this.link.sendBinary(micMessage(this.micSeq++, performance.timeOrigin * 1000 + performance.now() * 1000, samples));
  }

  // ---------------------------------------------------------------- CW

  /** Queue text (or clear with `clear: true`). Resolves with the daemon's {queued, dropped, pending}. */
  async cw(text, { clear = false } = {}) {
    if (!this.link?.isOpen) throw new Error('The uplink is not connected');
    const r = await this.link.request('nbtx.cw', { ...(text != null ? { text } : {}), clear });
    return r.cw;
  }

  // ---------------------------------------------------------------- FT8 / FT4

  /** nbtx.ft8: any of {text, parity, enabled, halt}. */
  async ft8(body) {
    if (!this.link?.isOpen) throw new Error('The uplink is not connected');
    const r = await this.link.request('nbtx.ft8', body);
    return r.ft8;
  }

  _log(entry) {
    const f = this.state.nbtxFt8;
    const log = [...f.log, { at: Date.now(), ...entry }].slice(-LOG_MAX);
    this.store.set({ nbtxFt8: { ...f, log } });
  }

  _qsoChanged() {
    const q = this.qso;
    q.myCall = (this.state.myCall || '').toUpperCase();
    this.store.set({ nbtxFt8: { ...this.state.nbtxFt8, qso: { dxCall: q.dxCall, dxGrid: q.dxGrid, report: q.report, rcvd: q.rcvd, tx: q.tx, parity: q.parity, done: q.done, messages: q.messages() } } });
  }

  /** Pick message n (and parity) for the next transmissions; sent to the daemon when the uplink controls. */
  async selectTx(n, { parity = this.qso.parity, enable } = {}) {
    this.qso.myCall = (this.state.myCall || '').toUpperCase();
    this.qso.tx = n;
    this.qso.parity = parity;
    this._qsoChanged();
    if (!(this.state.nbtxMine && this.link?.isOpen)) return null;
    const text = n ? this.qso.text(n) : '';
    const body = { text: text || '', parity };
    if (enable != null) body.enabled = enable && !!text;
    if (n === 0) body.enabled = false;
    return this.ft8(body);
  }

  /** A decode was chosen in the list: answer it. */
  pick(row) {
    this.qso.myCall = (this.state.myCall || '').toUpperCase();
    const r = this.qso.pick(row);
    this._qsoChanged();
    if (r) return this.selectTx(r.tx, { parity: r.parity });
    return null;
  }

  newQso() { this.qso.reset(); this._qsoChanged(); return this.selectTx(6); }

  _decodes(d) {
    const me = (this.state.myCall || '').toUpperCase();
    if (!me) return;
    this.qso.myCall = me;
    for (const row of d.rows || []) {
      const to = String(row.message || '').split(/\s+/)[0];
      if (to === me) this._log({ dir: 'rx', slot: row.slot, text: row.message, snr: row.snr });
      if (!this.prefs.autoSeq) continue;
      const r = this.qso.onDecode(row);
      if (r) this.selectTx(r.tx, { parity: r.parity, enable: r.tx !== 0 }).catch(() => {});
    }
    this._qsoChanged();
  }

  _event(m) {
    if (m.type === 'nbtx.ft8_tx') {
      this._log({ dir: 'tx', slot: m.slot, text: m.text, dt: m.dt });
    } else if (m.type === 'nbtx.ft8_done' && m.complete) {
      const n = [1, 2, 3, 4, 5, 6].find((k) => this.qso.text(k) === m.text);
      const r = n ? this.qso.sent(n) : null;
      if (r && r.tx === 0) this.selectTx(0).catch(() => {});
      this._qsoChanged();
    }
  }

  /** The parity of the slot that comes next (for "call CQ now"). */
  static nextParity(nowS = Date.now() / 1000, period = 15) {
    return slotParity(Math.ceil(nowS / period) * period, period);
  }
}
