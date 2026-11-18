// RADE V1 digital voice (FreeDV's radio autoencoder) in the browser: the
// narrowband session's 12 kHz audio (the kind-5 blocks the speaker gets)
// goes into plutosat-rade's Worker (WebAssembly, ../../../rust/crates/
// plutosat-rade/js), whose decoded speech (16 kHz, in 120 ms bursts while
// a RADE signal is in sync) plays through its own AudioStreamPlayer. While
// RADE is on, the receiver's own sound (the modem hiss) is muted.
//
// RADE sits in a USB channel: its 30 carriers fill 750 - 2250 Hz of audio,
// so the dial goes 1.5 kHz below the signal's centre; it corrects about
// +-50 Hz of mistuning by itself (the status shows the offset).
//
// Store keys: radeOn (bool, kept in the browser), radeState ('off' | 'loading'
//   | 'running' | 'error'), radeError (text), radeStatus ({sync, snr,
//   freqOffset, overs, ms, heard}: heard = seconds of speech decoded).
// Transmit: see rade-tx.js (RadeTxEncoder) for the narrowband transmitter.
import { pcmToFloat } from './ft8-time.js';

const KEY = 'plutosat-rade';
export const RADE_SPEECH_RATE = 16000;
export const RADE_AUDIO_TARGET = 0.2;       // s: the decoded speech comes in 120 ms bursts

function load() {
  try { return JSON.parse(localStorage.getItem(KEY)) || {}; } catch { return {}; }
}

// Vite bundles the worker only for this literal form of new Worker(new URL(...))
export const createRadeWorker = () => new Worker(new URL('../../../rust/crates/plutosat-rade/js/rade-worker.js', import.meta.url), { type: 'module' });
export const radeWasmUrl = () => new URL('../../../rust/crates/plutosat-rade/js/plutosat_rade.wasm', import.meta.url).href;

/** The status line for the receiver card. Pure (unit-tested). */
export function radeStatusText(state) {
  if (!state.radeOn) return 'off';
  if (state.radeState === 'loading') return 'loading the decoder…';
  if (state.radeState === 'error') return `error: ${state.radeError ?? 'unknown'}`;
  if (state.radeState !== 'running') return 'stopped';
  const s = state.radeStatus || {};
  if (!s.sync) return s.overs ? `no signal · ${s.overs} over${s.overs === 1 ? '' : 's'} heard` : 'listening for RADE…';
  const off = s.freqOffset != null ? ` · ${s.freqOffset >= 0 ? '+' : ''}${s.freqOffset.toFixed(0)} Hz` : '';
  return `in sync · SNR ${Math.round(s.snr ?? 0)} dB${off}`;
}

export class NbRade {
  /**
   * @param {object} nb  the NbController
   * @param {object} o
   * @param {() => Worker} [o.createWorker]  (tests) the worker factory
   * @param {string|ArrayBuffer} [o.wasm]     the module's URL (default: the asset Vite emits) or its bytes
   * @param {() => object} [o.createPlayer]   the speech player factory (an AudioStreamPlayer,
   *   see audio.js createSpeechPlayer; none: decode without sound)
   */
  constructor(nb, { createWorker = null, wasm = null, createPlayer = null } = {}) {
    this.nb = nb;
    this.store = nb.store;
    this.createWorker = createWorker ?? createRadeWorker;
    this.wasm = wasm ?? radeWasmUrl();
    this.createPlayer = createPlayer;
    this.player = null;
    this.worker = null;
    this.rate = null;          // the session audio's rate the worker was set up for
    this.session = null;
    this.time = 0;             // stream time of the decoded speech, s
    this.heard = 0;            // s of speech decoded
    this.lastStatusAt = 0;
    this.store.set({ radeOn: !!load().on, radeState: 'off', radeError: null, radeStatus: { sync: false, snr: null, freqOffset: null, overs: 0, ms: null, heard: 0 } });
  }

  get on() { return this.store.state.radeOn; }

  /** Turn RADE receive on or off (kept in this browser). */
  setOn(on) {
    on = !!on;
    if (on === this.on && (!on || this.worker)) return;
    this.store.set({ radeOn: on });
    try { localStorage.setItem(KEY, JSON.stringify({ on })); } catch { /* private mode */ }
    if (on && this.nb.active) this.start();
    else this.stop();
  }

  /** Start the worker (the Narrowband view is shown and RADE is on). */
  start() {
    if (!this.on || this.worker) return;
    let w;
    try { w = this.createWorker(); } catch (err) { this._fail(err); return; }
    this.worker = w;
    this.rate = null;
    this.session = null;
    w.onmessage = (e) => this._onMessage(e.data);
    w.onerror = (e) => { e.preventDefault?.(); this._fail(e.message || 'the RADE worker failed to load (is plutosat_rade.wasm built?)'); };
    this.player ??= this.createPlayer?.() ?? null;
    if (this.player) {
      this.player.volume = this.store.state.nbVolume;
      this.player.muted = this.store.state.nbMuted;
    }
    // the receiver's own sound (the modem signal) is muted while RADE plays
    this.nb.audio.suppressed = true;
    if (this.nb.audio.running) this.player?.start?.().catch(() => {});
    this.store.set({ radeState: 'loading', radeError: null });
  }

  stop() {
    this.worker?.terminate();
    this.worker = null;
    this.player?.flush?.();
    this.nb.audio.suppressed = false;
    this.store.set({ radeState: 'off' });
  }

  /** Start sound (from a click or tap, with the receiver's). */
  startAudio() { return this.worker && this.player ? this.player.start() : Promise.resolve(); }

  setVolume(volume, muted) {
    if (!this.player) return;
    this.player.volume = volume;
    this.player.muted = muted;
  }

  /** A kind-5 block of this session (from NbController.onAudio). */
  push(f) {
    if (!this.worker) return;
    const rate = f.sampleRate || 12000;
    if (rate !== this.rate) {
      this.rate = rate;
      this.worker.postMessage({ type: 'init', wasm: this.wasm, rx: { modemRate: rate, speechRate: RADE_SPEECH_RATE } });
    }
    if (f.session !== this.session) {
      if (this.session != null) this.worker.postMessage({ type: 'rxReset' });
      this.session = f.session;
    }
    const samples = pcmToFloat(f.pcm);
    this.worker.postMessage({ type: 'rx', samples }, [samples.buffer]);
  }

  /** The session ended or was retuned far: start over. */
  reset() {
    this.session = null;
    this.worker?.postMessage({ type: 'rxReset' });
    this.player?.flush?.();
  }

  _fail(err) {
    this.worker?.terminate();
    this.worker = null;
    this.nb.audio.suppressed = false;
    this.store.set({ radeState: 'error', radeError: String(err?.message ?? err) });
  }

  _onMessage(m) {
    if (m.type === 'ready') { this.store.set({ radeState: 'running', radeError: null }); return; }
    if (m.type === 'error') { this._fail(m.message); return; }
    if (m.type !== 'rx') return;
    const st = this.store.state.radeStatus;
    this.heard += m.audio.length / RADE_SPEECH_RATE;
    if (m.audio.length && this.player) {
      this.player.push(m.audio, { rate: RADE_SPEECH_RATE, time: this.time });
      this.time += m.audio.length / RADE_SPEECH_RATE;
    }
    const now = performance.now();
    const overs = st.overs + (m.eoo ? 1 : 0);
    // the store changes on sync changes, an end of over, else at most 4 times a second
    if (m.sync !== st.sync || m.eoo || now - this.lastStatusAt > 250) {
      this.lastStatusAt = now;
      this.store.set({ radeStatus: { sync: m.sync, snr: m.sync ? m.snr : st.snr, freqOffset: m.sync ? m.freqOffset : st.freqOffset, overs, ms: m.ms, heard: this.heard } });
    }
  }

  close() { this.stop(); this.player?.close?.(); this.player = null; }
}
