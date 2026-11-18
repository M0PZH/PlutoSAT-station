// The browser's narrowband session (docs/api.md section 6): opened with
// nb.open when the Narrowband view is entered, closed when it is left; its
// settings, the replies, the channel table and the "no free channel" state.
//
// Store keys it keeps:
//   nbConfig     nb.config (GET /api/nb without the tables)
//   nbTable      {sessions, channel_table, channels_free, at} from GET /api/nb (polled: the daemon does
//                not push other users' sessions)
//   nbSession    this connection's session object (null: none)
//   nbWant       the settings this browser wants (the UI shows these; they lead the replies while tuning)
//   nbState      'off' | 'opening' | 'open' | 'full' (no free channel) | 'watch' (overview only)
//                | 'busy' | 'unavailable' | 'closed' | 'error'
//   nbError      {code, message} of the last failure, or null
// Store events: 'nb.spectrum', 'nb.zoom' (kind 4 frames), 'nb.audio' (kind 5), 'nb.meter' (kind 6).
import { api } from '../api/rest.js';
import { DEFAULT_FILTER, DEFAULT_CW_PITCH, clampDial, dialForModeChange } from './tuning.js';
import { NbAudio, NB_AUDIO_DEFAULT_TARGET, createSpeechPlayer } from './audio.js';
import { NbFt8 } from './ft8.js';
import { NbRade, RADE_AUDIO_TARGET } from './rade.js';

const SETTINGS_KEY = 'plutosat-nb';
const SEND_INTERVAL_MS = 40;       // nb.set while dragging: at most 25 per second
const POLL_MS = 2000;

function loadSettings() {
  try { return JSON.parse(localStorage.getItem(SETTINGS_KEY)) || {}; } catch { return {}; }
}

export class NbController {
  constructor(station) {
    this.station = station;
    this.store = station.store;
    this.socket = station.socket;
    const s = loadSettings();
    this.store.set({
      nbConfig: null, nbTable: null, nbSession: null, nbState: 'off', nbError: null,
      nbWant: { freq_hz: s.freq_hz ?? 0, mode: s.mode ?? 'usb', filter_hz: s.filter_hz ?? DEFAULT_FILTER[s.mode ?? 'usb'],
        agc: s.agc ?? 'medium', cw_pitch_hz: s.cw_pitch_hz ?? DEFAULT_CW_PITCH },
      nbVolume: s.volume ?? 0.8, nbMuted: !!s.muted, nbAudioTarget: s.audioTarget ?? NB_AUDIO_DEFAULT_TARGET,
    });
    // the session's sound: 12 kHz PCM into hamui/media's AudioStreamPlayer (audio.js)
    this.audio = new NbAudio({ target: this.state.nbAudioTarget });
    this.audio.volume = this.state.nbVolume;
    this.audio.muted = this.state.nbMuted;
    // FT8 / FT4 decoding of the same audio (a WebAssembly worker, while the view is shown)
    this.ft8 = new NbFt8(this);
    // RADE digital voice decoding of the same audio (a WebAssembly worker, while on and the view is shown)
    this.rade = new NbRade(this, { createPlayer: () => createSpeechPlayer({ target: RADE_AUDIO_TARGET }) });
    this.active = false;       // the Narrowband view is shown
    this.reqId = 1000;
    this.lastSent = 0;         // id of the newest nb.set / nb.open sent
    this.pending = null;       // settings waiting for the send timer
    this._sendTimer = 0;
    this._pollTimer = 0;
    this._closing = false;
  }

  get state() { return this.store.state; }

  // ---------------------------------------------------------- view lifecycle

  /** The Narrowband view is shown: open a session (unless watching only) and poll the table. */
  enter() {
    if (this.active) return;
    this.active = true;
    this._poll();
    this._pollTimer = setInterval(() => this._poll(), POLL_MS);
    this.open();
    this.ft8.start();
    this.rade.start();
  }

  /** The view is left: close the session (the channel goes back to the others). */
  leave() {
    if (!this.active) return;
    this.active = false;
    clearInterval(this._pollTimer);
    this.close();
    this.ft8.stop();
    this.rade.stop();
    this.store.set({ nbState: 'off', nbError: null });
  }

  /** Open (or re-open) the session with the wanted settings. */
  open() {
    if (!this.active) return;
    const w = this.state.nbWant;
    const msg = { type: 'nb.open', id: ++this.reqId, mode: w.mode, filter_hz: w.filter_hz, agc: w.agc, cw_pitch_hz: w.cw_pitch_hz };
    if (w.freq_hz) msg.freq_hz = Math.round(w.freq_hz);
    this.lastSent = msg.id;
    this.pending = null;
    if (this.socket.send(msg)) this.store.set({ nbState: 'opening', nbError: null });
    // else: sent when the socket opens (onOpen)
  }

  close() {
    clearTimeout(this._sendTimer);
    this._sendTimer = 0;
    this.audio.reset();
    this.ft8.reset();
    this.rade.reset();
    this.pending = null;
    if (this.state.nbSession) { this._closing = true; this.socket.send({ type: 'nb.close' }); }
    this.store.set({ nbSession: null });
    this.station.emitNbReset?.();
  }

  /** Give up on a receiver for now: watch the overview only. */
  watchOnly() {
    this.close();
    this.store.set({ nbState: 'watch', nbError: null });
  }

  retry() { this.store.set({ nbError: null }); this.open(); }

  // ---------------------------------------------------------- settings

  /**
   * Change settings (any subset of api.md 6.1). The wanted settings change at
   * once (the UI follows them); nb.set goes out at most every 40 ms with the
   * newest values merged. A mode change keeps the signal heard at the pitch
   * (see dialForModeChange) unless the patch also sets freq_hz.
   */
  set(patch) {
    const w = { ...this.state.nbWant };
    const out = { ...patch };
    if (patch.mode && patch.mode !== w.mode) {
      if (patch.freq_hz == null && w.freq_hz) out.freq_hz = dialForModeChange(w.freq_hz, w.mode, patch.mode, w.cw_pitch_hz);
      const filters = this.state.nbConfig?.filters?.[patch.mode];
      if (patch.filter_hz == null && filters && !filters.includes(w.filter_hz)) out.filter_hz = DEFAULT_FILTER[patch.mode];
      else if (patch.filter_hz == null && !filters) out.filter_hz = DEFAULT_FILTER[patch.mode];
    }
    if (out.freq_hz != null) out.freq_hz = Math.round(clampDial(out.freq_hz, this.state.nbConfig));
    Object.assign(w, out);
    this.store.set({ nbWant: w });
    this._save(w);
    if (!this.state.nbSession) return;
    this.pending = { ...(this.pending || {}), ...out };
    if (!this._sendTimer) this._flush();
  }

  _flush() {
    this._sendTimer = 0;
    if (!this.pending || !this.state.nbSession) return;
    const msg = { type: 'nb.set', id: ++this.reqId, ...this.pending };
    this.pending = null;
    this.lastSent = msg.id;
    this.socket.send(msg);
    this._sendTimer = setTimeout(() => this._flush(), SEND_INTERVAL_MS);
  }

  _save(w = this.state.nbWant) {
    const { nbVolume: volume, nbMuted: muted, nbAudioTarget: audioTarget } = this.state;
    try { localStorage.setItem(SETTINGS_KEY, JSON.stringify({ ...w, volume, muted, audioTarget })); } catch { /* private mode */ }
  }

  // ---------------------------------------------------------- sound

  /** Start sound: call from a click or tap (browsers allow audio only then). */
  startAudio() {
    if (!NbAudio.supported) return Promise.reject(new Error('This page cannot play sound: AudioWorklet needs HTTPS or localhost'));
    return Promise.all([this.audio.start(), this.rade.startAudio()]).then(() => this.store.emit('nb.audio-state'));
  }

  setVolume(volume, muted = this.state.nbMuted) {
    this.audio.volume = volume;
    this.audio.muted = muted;
    this.rade.setVolume(volume, muted);
    this.store.set({ nbVolume: volume, nbMuted: muted });
    this._save();
  }

  setAudioTarget(sec) {
    this.audio.setTarget(sec);
    this.store.set({ nbAudioTarget: sec });
    this._save();
  }

  /** A kind-5 message: this session's audio. */
  onAudio(f) {
    const s = this.state.nbSession;
    if (!s || f.session !== s.id) return;
    this.audio.push(f);
    this.ft8.push(f);
    this.rade.push(f);
  }

  // ---------------------------------------------------------- daemon messages

  /** The socket (re)opened: a new connection has no session. */
  onOpen() {
    this.store.set({ nbSession: null });
    this.station.emitNbReset?.();
    if (this.active && !['watch', 'full'].includes(this.state.nbState)) this.open();
    if (this.active) this._poll();
  }

  onMessage(m) {
    switch (m.type) {
      case 'ft8.decodes':
        this.ft8.onDaemon(m);
        return true;
      case 'ft8.status':
        this.ft8.onDaemonStatus(m);
        return true;
      case 'nb.config': {
        const { type, ...c } = m;
        this.store.set({ nbConfig: c });
        return true;
      }
      case 'nb.session': {
        const { type, request_id: rid, ...s } = m;
        const prev = this.state.nbSession;
        if (!this.active) {
          // a late reply after leaving the view: give the channel back
          this.socket.send({ type: 'nb.close' });
          return true;
        }
        this.store.set({ nbSession: s, nbState: 'open', nbError: null });
        if (prev && prev.id !== s.id) this.station.emitNbReset?.();
        // the reply to the newest request (and nothing waiting): adopt the
        // daemon's settings (it may have clamped or defaulted some)
        if ((rid == null || rid === this.lastSent) && !this.pending) {
          const c = s.config || {};
          const w = { ...this.state.nbWant, freq_hz: c.freq_hz ?? s.freq_hz, mode: c.mode ?? s.mode, filter_hz: c.filter_hz ?? s.filter_hz,
            agc: c.agc ?? s.agc, cw_pitch_hz: c.cw_pitch_hz ?? this.state.nbWant.cw_pitch_hz };
          this.store.set({ nbWant: w });
          this._save(w);
        }
        if (!prev) this._poll();
        return true;
      }
      case 'nb.closed': {
        const mine = this._closing;
        this._closing = false;
        this.store.set({ nbSession: null });
        this.station.emitNbReset?.();
        if (!this.active || mine || m.reason === 'closed') {
          if (this.active && !mine && this.state.nbState === 'open') this.store.set({ nbState: 'closed', nbError: { code: 'closed', message: 'The receiver was closed.' } });
          return true;
        }
        const why = { radio: 'The RX LO moved; the frequency is outside the received band.', error: 'The narrowband core failed.', shutdown: 'The station is shutting down.' }[m.reason] || m.reason;
        this.store.set({ nbState: 'closed', nbError: { code: m.reason, message: why } });
        return true;
      }
      case 'error':
        if (!m.request?.startsWith?.('nb.')) return false;
        this._onError(m);
        return true;
      default:
        return false;
    }
  }

  _onError(m) {
    const code = m.code || 'error';
    if (m.request === 'nb.open') {
      const state = { no_free_channel: 'full', busy: 'busy', unavailable: 'unavailable' }[code] || 'error';
      this.store.set({ nbState: state, nbError: { code, message: m.message } });
      if (state === 'full') this._poll();
      return;
    }
    if (code === 'no_session' && this.active && this.state.nbState === 'open') { this.store.set({ nbSession: null }); this.open(); return; }
    // nb.set rejected (e.g. outside the overview): back to the daemon's settings
    const s = this.state.nbSession;
    if (s?.config) this.store.set({ nbWant: { ...this.state.nbWant, ...s.config } });
    this.store.set({ nbError: { code, message: m.message } });
  }

  async _poll() {
    try {
      const nb = await api.nb();
      const { channel_table: table = [], sessions = [], stats, ...cfg } = nb || {};
      this.store.set({ nbTable: { sessions, channel_table: table, channels_free: cfg.channels_free, channels: cfg.channels, stats, at: Date.now() } });
      if (!this.state.nbConfig) this.store.set({ nbConfig: cfg });
      else this.store.set({ nbConfig: { ...this.state.nbConfig, channels_free: cfg.channels_free, channels: cfg.channels } });
      if (!this.state.nbWant.freq_hz && cfg.centre_hz) this.store.set({ nbWant: { ...this.state.nbWant, freq_hz: cfg.centre_hz } });
    } catch { /* offline: the socket state shows it */ }
  }
}
