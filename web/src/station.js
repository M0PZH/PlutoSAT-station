// The station model: REST state, the /ws connection and the shared store the
// dashboard widgets read. Widgets subscribe to streams through
// station.want(), which keeps the socket's subscription set in step.
//
// Store keys:
//   role, session, info, radio, spectrumCfg, conn {state, retryIn, reason}
//   slot (selected receive slot), rx0 / rx1 (slot objects: available, running, config),
//   status0 / status1 (rx.status), media0 / media1 (rx.media), events (newest first)
//   lnbLo (Hz: the daemon's radio.lnb_lo_hz; the browser's override only when the daemon sends none),
//   lnbLoSource ('station' | 'browser'), lnbLoOverride (Hz), audioTarget (s), view ('datv' | 'nb'), client (hello.client),
//   myCall (the user's callsign, for the FT8 decodes; kept in the browser)
//   nb* (src/nb/controller.js), ft8* (src/nb/ft8.js), rec* (src/nb/recorder.js: the station's recorder), tx* (src/tx/controller.js: DATV transmit),
//   nbtx* (src/nbtx/controller.js: narrowband transmit)
// Store events: 'spectrum' (wideband), 'nb.spectrum', 'nb.zoom', 'constellation', 'video', 'audio',
//   'nb.audio', 'nb.meter' (parsed binary messages), 'nb.reset' (the session ended or changed);
//   'video' / 'audio' with source 128 are the TX preview (tx0.video / tx0.audio)
import { createStore } from 'hamui-dashboard';
import { api, ServerClock, setUnauthorizedHandler } from './api/rest.js';
import { Socket } from './api/socket.js';
import { KIND, spectrumStream } from './api/frames.js';
import { DEFAULT_LNB_LO } from './freq.js';
import { NbController } from './nb/controller.js';
import { TxController } from './tx/controller.js';
import { NbTxController } from './nbtx/controller.js';
import { RecorderFeed } from './nb/recorder.js';

const SETTINGS_KEY = 'plutosat-settings';

function loadSettings() {
  try { return JSON.parse(localStorage.getItem(SETTINGS_KEY)) || {}; } catch { return {}; }
}

export class Station {
  constructor({ onLoggedOut } = {}) {
    const s = loadSettings();
    this.store = createStore({
      role: 'none', session: null, info: null, radio: null, spectrumCfg: null,
      conn: { state: 'idle' }, slot: s.slot ?? 0,
      rx0: null, rx1: null, status0: null, status1: null, media0: null, media1: null,
      events: [], lnbLoOverride: s.lnbLo ?? DEFAULT_LNB_LO, lnbLo: s.lnbLo ?? DEFAULT_LNB_LO, lnbLoSource: 'browser',
      audioTarget: s.audioTarget ?? 0.12, view: ['nb', 'tx', 'nbtx'].includes(s.view) ? s.view : 'datv', client: null,
      sCalDb: s.sCalDb ?? null, ssbPitch: s.ssbPitch ?? null, myCall: s.myCall ?? '',
    });
    this.store.station = this;
    this.players = new Map();     // slot -> Player (registered by the video widget)
    this.serverClock = new ServerClock();
    this.socket = new Socket({ url: '/ws' });
    this.onLoggedOut = onLoggedOut;
    this.nb = new NbController(this);
    this.tx = new TxController(this);
    this.nbtx = new NbTxController(this);
    this.recorder = new RecorderFeed(this);
    setUnauthorizedHandler(() => this._checkSession());
    this._bind();
  }

  get state() { return this.store.state; }

  saveSettings(patch) {
    this.store.set(patch);
    if ('lnbLoOverride' in patch) this._updateLnbLo();
    if ('myCall' in patch) this.nb.ft8.setMyCall(this.store.state.myCall);
    const { slot, lnbLoOverride, audioTarget, view, sCalDb, ssbPitch, myCall } = this.store.state;
    try { localStorage.setItem(SETTINGS_KEY, JSON.stringify({ slot, lnbLo: lnbLoOverride, audioTarget, view, sCalDb, ssbPitch, myCall })); } catch { /* private mode */ }
  }

  /** The LNB LO for display: the daemon's (radio.lnb_lo_hz, protocol 1.1), else the browser's setting. */
  _updateLnbLo() {
    const st = this.store.state;
    const d = st.radio?.lnb_lo_hz ?? st.nbConfig?.lnb_lo_hz;
    if (Number.isFinite(d) && d > 0) this.store.set({ lnbLo: d, lnbLoSource: 'station' });
    else this.store.set({ lnbLo: st.lnbLoOverride, lnbLoSource: 'browser' });
  }

  emitNbReset() { this.store.emit('nb.reset'); }

  async start(session) {
    this.store.set({ session, role: session.role });
    const info = await this.serverClock.measure();
    this.store.set({ info });
    const [radio, slots] = await Promise.all([api.radio().catch(() => null), api.slots().catch(() => [])]);
    const patch = { radio };
    for (const sl of slots || []) {
      patch[`rx${sl.slot}`] = sl;
      if (sl.status) patch[`status${sl.slot}`] = sl.status;
    }
    if (patch.rx1 && !patch.rx1.available && this.state.slot === 1) patch.slot = 0;
    this.store.set(patch);
    this._updateLnbLo();
    this.tx.load();
    this.nbtx.load();
    api.spectrum().then((c) => this.store.set({ spectrumCfg: c })).catch(() => {});
    this.socket.connect();
    // keep the daemon clock offset fresh (latency figures)
    this._clockTimer = setInterval(() => this.serverClock.measure().catch(() => {}), 30000);
    for (let i = 1; i <= 4; i++) setTimeout(() => this.serverClock.measure().catch(() => {}), i * 700);
  }

  stop() {
    clearInterval(this._clockTimer);
    this.socket.close();
  }

  /** Subscribe to streams while a widget needs them. Returns the release function. */
  want(streams, options) { return this.socket.want(streams, options); }

  async _checkSession() {
    try {
      const s = await api.session();
      if (s.role === 'none' && s.login_required) { this.stop(); this.onLoggedOut?.(); return true; }
      if (s.role !== this.state.role) this.store.set({ role: s.role, session: s });
    } catch { /* offline: the socket shows it */ }
    return false;
  }

  _bind() {
    const sock = this.socket, store = this.store;
    let failures = 0;
    sock.addEventListener('state', (e) => {
      store.set({ conn: e.detail });
      if (e.detail.state === 'open') { failures = 0; this.nb.onOpen(); }
    });
    store.watch(['radio', 'nbConfig'], () => this._updateLnbLo());
    sock.addEventListener('disconnect', async (e) => {
      // an upgrade refused before opening is often an expired session (401)
      if (!e.detail.opened && ++failures >= 2) {
        if (await this._checkSession()) return;
      }
      if (e.detail.opened) {
        // refresh the REST state on reconnect (the daemon may have restarted)
        api.slots().then((slots) => {
          const patch = {};
          for (const sl of slots || []) patch[`rx${sl.slot}`] = sl;
          store.set(patch);
        }).catch(() => {});
        this.tx.load();
      }
    });
    sock.addEventListener('message', (e) => this._onJson(e.detail));
    sock.addEventListener('frame', (e) => {
      const f = e.detail;
      switch (f.kind) {
        case KIND.VIDEO: store.emit('video', f); break;
        case KIND.AUDIO: store.emit('audio', f); break;
        case KIND.CONSTELLATION: store.emit('constellation', f); break;
        case KIND.SPECTRUM: store.emit(spectrumStream(f.source), f); break;
        case KIND.NB_AUDIO: this.nb.onAudio(f); store.emit('nb.audio', f); break;
        case KIND.NB_METER: store.emit('nb.meter', f); break;
        default: break;
      }
    });
  }

  _onJson(m) {
    const store = this.store;
    if (this.nb.onMessage(m)) return;
    if (this.tx.onMessage(m)) return;
    if (this.nbtx.onMessage(m)) return;
    if (this.recorder.onMessage(m)) return;
    switch (m.type) {
      case 'hello':
        if (m.role && m.role !== store.state.role) store.set({ role: m.role });
        store.set({ client: m.client ?? null, protocolMinor: m.protocol_minor ?? 0 });
        break;
      case 'rx.status':
        store.set({ [`status${m.slot}`]: m });
        break;
      case 'rx.config': {
        const prev = store.state[`rx${m.slot}`] || { slot: m.slot, available: true };
        store.set({ [`rx${m.slot}`]: { ...prev, running: m.running, config: m.config } });
        break;
      }
      case 'rx.media':
        store.set({ [`media${m.slot}`]: m });
        break;
      case 'radio': {
        const { type, ...r } = m;
        store.set({ radio: r });
        break;
      }
      case 'beacon.status': {
        const { type, ...b } = m;
        store.set({ beacon: b });
        break;
      }
      case 'spectrum.config': {
        const { type, ...c } = m;
        store.set({ spectrumCfg: c });
        break;
      }
      case 'event':
        store.set({ events: [m, ...store.state.events].slice(0, 200) });
        break;
      case 'pong':
        if (m.sentAt != null && m.mono_us != null) this.serverClock.sample(m.sentAt, performance.now() / 1000, m.mono_us);
        break;
      case 'error':
        console.warn('plutosatd:', m.message);
        break;
      default:
        break;   // unknown types are ignored (api.md)
    }
  }

  // ---- actions (errors propagate to the caller, which shows them) ----

  async configureSlot(n, patch, { start = false } = {}) {
    const sl = await api.setSlot(n, patch);
    this.store.set({ [`rx${n}`]: sl, ...(sl.status ? { [`status${n}`]: sl.status } : {}) });
    if (start && !sl.running) return this.startSlot(n);
    return sl;
  }

  async startSlot(n) {
    const sl = await api.start(n);
    this.store.set({ [`rx${n}`]: sl });
    return sl;
  }

  async stopSlot(n) {
    const sl = await api.stop(n);
    this.store.set({ [`rx${n}`]: sl });
    return sl;
  }

  async setRadio(patch) {
    const r = await api.setRadio(patch);
    this.store.set({ radio: r });
    return r;
  }
}
