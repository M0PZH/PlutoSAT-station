// FT8 / FT4 foreground decoding in the browser: the narrowband session's
// 12 kHz audio (the same kind-5 blocks that go to AudioStreamPlayer) goes,
// stamped with its UTC (ft8-time.js), into plutosat-ft8's decoding Worker
// (WebAssembly, ../../../rust/crates/plutosat-ft8/js), which posts the
// decodes of each slot. While this browser's decoder is off, the decodes of
// the daemon's background decoder (api.md 6.5, WebSocket stream `ft8`, if
// it runs) go to the same list instead.
//
// Store keys: ft8Mode ('off' | 'FT8' | 'FT4', kept in the browser),
//   ft8State ('off' | 'loading' | 'running' | 'error'), ft8Error (text),
//   ft8Stats ({slots, decodes, ms, clock: 'daemon' | 'arrival', lastSlot}),
//   ft8Selected (the selected decode, a DecodeList ham:select detail plus rfHz),
//   ft8Daemon (the daemon decoder's ft8.status, or null)
// Store events: 'ft8.decodes' ({slot, mode, rows, source: 'browser' | 'daemon'}), 'ft8.clear'.
import { Ft8Clock, Ft8Feed, SLOT_SECONDS, pcmToFloat, decodeRow, DecodeDedupe } from './ft8-time.js';

const KEY = 'plutosat-ft8';
const HISTORY = 500;

function load() {
  try { return JSON.parse(localStorage.getItem(KEY)) || {}; } catch { return {}; }
}

export class NbFt8 {
  /**
   * @param {object} nb  the NbController
   * @param {object} o
   * @param {() => Worker} [o.createWorker]  (tests) the worker factory
   * @param {string|ArrayBuffer} [o.wasm]  the module's URL (default: the asset Vite emits) or its bytes
   */
  constructor(nb, { createWorker = null, wasm = null } = {}) {
    this.nb = nb;
    this.store = nb.store;
    this.createWorker = createWorker ?? (() => new Worker(new URL('../../../rust/crates/plutosat-ft8/js/ft8-worker.js', import.meta.url), { type: 'module' }));
    this.wasm = wasm ?? new URL('../../../rust/crates/plutosat-ft8/js/plutosat_ft8.wasm', import.meta.url).href;
    const s = load();
    this.store.set({
      ft8Mode: SLOT_SECONDS[s.mode] ? s.mode : 'off', ft8State: 'off', ft8Error: null, ft8Selected: null,
      ft8Stats: { slots: 0, decodes: 0, ms: null, clock: null, lastSlot: null }, ft8Daemon: null,
    });
    this._daemonRelease = null; // the `ft8` stream subscription (while the browser decoder is off)
    this.history = [];         // rows, oldest first (a remounted DecodeList refills from here)
    this.worker = null;
    this.clock = new Ft8Clock();
    this.feed = null;
    this.dedupe = new DecodeDedupe();
    this.session = null;
    this.dials = new Map();    // slot (relative to the feed base) -> {dialHz, mode, cwPitch} at its start
  }

  get mode() { return this.store.state.ft8Mode; }

  /** Turn decoding on ('FT8' / 'FT4') or off. */
  setMode(mode) {
    const m = SLOT_SECONDS[mode] ? mode : 'off';
    if (m === this.mode && (m === 'off' || this.worker)) return;
    this.store.set({ ft8Mode: m });
    try { localStorage.setItem(KEY, JSON.stringify({ mode: m })); } catch { /* private mode */ }
    this.stop();
    if (m === 'off') this.store.set({ ft8Selected: null });
    if (this.nb.active) this.start();   // off: the daemon's decodes
  }

  /** Start the worker for the current mode (the Narrowband view is shown). */
  start() {
    if (this.mode === 'off') {
      // the daemon's decodes instead, if its decoder runs
      this._daemonRelease ??= this.nb.station?.want?.(['ft8']) ?? null;
      return;
    }
    if (this.worker) return;
    let w;
    try { w = this.createWorker(); } catch (err) { this._fail(err); return; }
    this.worker = w;
    this.feed = new Ft8Feed({ period: SLOT_SECONDS[this.mode] });
    this.clock.reset();
    this.session = null;
    this.dials.clear();
    w.onmessage = (e) => this._onMessage(e.data);
    w.onerror = (e) => { e.preventDefault?.(); this._fail(e.message || 'the FT8 worker failed to load'); };
    const call = this.store.state.myCall;
    w.postMessage({ type: 'init', wasm: this.wasm, mode: this.mode, calls: call ? [call] : [] });
    this.store.set({ ft8State: 'loading', ft8Error: null });
  }

  stop() {
    this._daemonRelease?.();
    this._daemonRelease = null;
    this.worker?.terminate();
    this.worker = null;
    this.feed = null;
    this.store.set({ ft8State: 'off' });
  }

  /** Your callsign changed: hashed calls (<...>) to it resolve. */
  setMyCall(call) { if (call) this.worker?.postMessage({ type: 'addCall', call }); }

  clear() { this.history = []; this.dedupe = new DecodeDedupe(); this.store.set({ ft8Selected: null }); this.store.emit('ft8.clear'); }

  /** A DecodeList ham:select detail: highlight that signal on the scopes (no retune). */
  select(d) { this.store.set({ ft8Selected: d && d.rfHz != null ? d : null }); }

  /**
   * A kind-5 block of this session (from NbController.onAudio). `utcNow`
   * and `perfNow` (s) are injectable for the tests.
   */
  push(f, { utcNow = Date.now() / 1000, perfNow = performance.now() / 1000 } = {}) {
    if (!this.worker || !this.feed) return;
    if (f.session !== this.session) { this.session = f.session; this.clock.reset(); }
    // the block's time stamp in performance time: the daemon's (mapped) or its arrival
    const recv = f.recvUs != null && f.recvUs >= 0 ? this.nb.station.serverClock?.toLocal(f.recvUs) ?? null : null;
    const source = recv != null ? 'daemon' : 'arrival';
    const at = recv ?? f.at ?? perfNow;
    const delay = (this.store.state.nbSession?.audio_delay_ms ?? 0) / 1000;
    const rate = f.sampleRate || 12000;
    if (rate !== this.clock.rate) { this.clock = new Ft8Clock({ rate }); this.feed = new Ft8Feed({ rate, period: SLOT_SECONDS[this.mode] }); }
    this.clock.add({ counter: f.counter, samples: f.samples, utc: at + (utcNow - perfNow), delay, source });
    const utc = this.clock.utcOf(f.counter);
    const msgs = this.feed.push(pcmToFloat(f.pcm), utc);
    // the receiver's dial at the start of each slot (the decodes' RF frequency)
    const period = SLOT_SECONDS[this.mode];
    const slot = Math.floor((utc - this.feed.base) / period + 1e-9) * period;
    if (!this.dials.has(slot)) {
      const w = this.store.state.nbWant;
      this.dials.set(slot, { dialHz: w.freq_hz, mode: w.mode, cwPitch: w.cw_pitch_hz });
      while (this.dials.size > 6) this.dials.delete(this.dials.keys().next().value);
    }
    for (const m of msgs) this.worker.postMessage(m, m.samples ? [m.samples.buffer] : []);
    const st = this.store.state.ft8Stats;
    if (st.clock !== source) this.store.set({ ft8Stats: { ...st, clock: source } });
  }

  /** `ft8.status` of the daemon's decoder. */
  onDaemonStatus(m) {
    const { type, ...s } = m;
    this.store.set({ ft8Daemon: s });
  }

  /**
   * `ft8.decodes` of the daemon's decoder: shown while this browser's
   * decoder is off (its own decodes come first otherwise).
   */
  onDaemon(m) {
    if (this.mode !== 'off' || !Array.isArray(m.decodes)) return;
    const rows = [];
    for (const r of m.decodes) {
      const row = decodeRow(r);
      row.rfHz = r.downlink_hz ?? null;   // downlink Hz, like the scopes
      row.source = 'daemon';
      if (this.dedupe.fresh(row)) rows.push(row);
    }
    if (!rows.length) return;
    this.history.push(...rows);
    if (this.history.length > HISTORY) this.history.splice(0, this.history.length - HISTORY);
    this.store.emit('ft8.decodes', { slot: m.slot, mode: m.mode, rows, source: 'daemon' });
  }

  /** The session ended: the feed starts over with the next one. */
  reset() { this.session = null; this.clock.reset(); }

  _fail(err) {
    this.worker?.terminate();
    this.worker = null;
    this.store.set({ ft8State: 'error', ft8Error: String(err?.message ?? err) });
  }

  _onMessage(m) {
    if (m.type === 'ready') { this.store.set({ ft8State: 'running', ft8Error: null }); return; }
    if (m.type === 'error') { this._fail(m.message); return; }
    if (m.type !== 'decodes') return;
    const base = this.feed?.base ?? 0;
    const at = this.dials.get(m.slot) ?? {};
    const rows = [];
    for (const r of m.results) {
      const row = decodeRow({ ...r, slot: r.slot + base }, at);
      if (row.rfHz != null) row.rfHz += this.store.state.lnbLo;    // downlink Hz, like the scopes
      if (this.dedupe.fresh(row)) rows.push(row);
    }
    const st = this.store.state.ft8Stats;
    this.store.set({ ft8Stats: { ...st, slots: st.slots + 1, decodes: st.decodes + rows.length, ms: m.ms, lastSlot: m.slot + base } });
    if (!rows.length) return;
    this.history.push(...rows);
    if (this.history.length > HISTORY) this.history.splice(0, this.history.length - HISTORY);
    this.store.emit('ft8.decodes', { slot: m.slot + base, mode: m.mode, rows, source: 'browser' });
  }
}
