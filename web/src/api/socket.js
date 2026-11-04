// The multiplexed /ws connection (docs/api.md section 3): reconnects with
// exponential backoff, resubscribes what the page wants, pings to detect a
// dead link, and tracks per-stream sequence gaps of binary messages.
//
//   const sock = new Socket({ url: '/ws' });
//   const release = sock.want(['rx0.status'], { spectrum: { bins: 1024, format: 'u8' } });
//   sock.addEventListener('message', (e) => e.detail);   // JSON objects
//   sock.addEventListener('frame', (e) => e.detail);     // parsed binary messages (+ gap)
//   sock.addEventListener('state', (e) => e.detail);     // {state, retryIn, attempt}
import { parseFrame, SeqTracker } from './frames.js';

/** Exponential backoff with jitter: 0.5 s, 1 s, 2 s ... up to `max`. Pure, for the tests. */
export class Backoff {
  constructor({ base = 0.5, max = 15, factor = 2, jitter = 0.25, random = Math.random } = {}) {
    Object.assign(this, { base, max, factor, jitter, random });
    this.attempt = 0;
  }
  next() {
    const d = Math.min(this.max, this.base * this.factor ** this.attempt);
    this.attempt++;
    return d * (1 - this.jitter + 2 * this.jitter * this.random());
  }
  reset() { this.attempt = 0; }
}

/**
 * Reference-counted stream subscriptions. `diff()` gives what to send to
 * reach the wanted set from what the server has; `all()` what to send after
 * a reconnect. Spectrum options (api.md 3.2: bins, format) are kept per
 * stream (`{spectrum: {...}, 'nb.spectrum': {...}}`); each stream with
 * options gets its own `subscribe` (the options apply to the spectrum
 * streams named in the same request), re-sent when they change. Pure, for
 * the tests.
 */
export class Subscriptions {
  constructor() { this.counts = new Map(); this.options = {}; this.sent = new Set(); this.sentOptions = new Map(); }

  add(streams, options) {
    for (const s of streams) this.counts.set(s, (this.counts.get(s) || 0) + 1);
    if (options) Object.assign(this.options, options);
    let done = false;
    return () => {
      if (done) return;
      done = true;
      for (const s of streams) {
        const n = (this.counts.get(s) || 0) - 1;
        if (n > 0) this.counts.set(s, n); else this.counts.delete(s);
      }
    };
  }

  wanted(available) {
    return [...this.counts.keys()].filter((s) => !available || available.includes(s)).sort();
  }

  /** Messages that move the server from `sent` to the wanted set; marks them sent. */
  diff(available) {
    const want = new Set(this.wanted(available));
    const sub = [...want].filter((s) => !this.sent.has(s));
    const unsub = [...this.sent].filter((s) => !want.has(s));
    const msgs = [];
    const plain = [];
    const withOpts = [];
    for (const s of want) {
      const o = this.options[s];
      const json = o ? JSON.stringify(o) : null;
      // re-sending a subscribe with new options changes them (api.md 3.2)
      if (json && (sub.includes(s) || this.sentOptions.get(s) !== json)) withOpts.push(s);
      else if (sub.includes(s)) plain.push(s);
      if (json) this.sentOptions.set(s, json); else this.sentOptions.delete(s);
    }
    if (plain.length) msgs.push({ type: 'subscribe', streams: plain.sort() });
    for (const s of withOpts.sort()) msgs.push({ type: 'subscribe', streams: [s], spectrum: this.options[s] });
    if (unsub.length) msgs.push({ type: 'unsubscribe', streams: unsub.sort() });
    for (const s of unsub) this.sentOptions.delete(s);
    this.sent = want;
    return msgs;
  }

  /** After a reconnect the server has nothing. */
  lost() { this.sent = new Set(); this.sentOptions = new Map(); }
}

export class Socket extends EventTarget {
  constructor({ url = '/ws', pingInterval = 10, pongTimeout = 8, backoff = {} } = {}) {
    super();
    this.url = url;
    this.pingInterval = pingInterval;
    this.pongTimeout = pongTimeout;
    this.backoff = new Backoff(backoff);
    this.subs = new Subscriptions();
    this.seq = new SeqTracker();
    this.state = 'idle';
    this.available = null;     // streams from hello
    this.hello = null;
    this.lastSeen = 0;
    this.pong = null;
    this.stats = { messages: 0, bytes: 0, gaps: 0, reconnects: 0, badFrames: 0 };
    this._pingId = 0;
    this._timers = new Set();
    this._closed = false;
  }

  _setState(state, extra = {}) {
    this.state = state;
    this.dispatchEvent(new CustomEvent('state', { detail: { state, ...extra } }));
  }

  _timer(fn, s) {
    const t = setTimeout(() => { this._timers.delete(t); fn(); }, s * 1000);
    this._timers.add(t);
    return t;
  }

  _clearTimers() { for (const t of this._timers) clearTimeout(t); this._timers.clear(); clearInterval(this._pinger); }

  connect() {
    this._closed = false;
    this._clearTimers();
    const u = new URL(this.url, location.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    this._setState('connecting', { attempt: this.backoff.attempt });
    let ws;
    try { ws = new WebSocket(u); } catch (err) { this._scheduleReconnect(String(err)); return; }
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      this.subs.lost();
      this.seq.reset();
      this.lastSeen = performance.now();
      this._pinger = setInterval(() => this._ping(), this.pingInterval * 1000);
    };
    ws.onmessage = (e) => this._onMessage(e.data);
    ws.onclose = (e) => {
      if (this.ws !== ws) return;
      this.ws = null;
      clearInterval(this._pinger);
      if (this._closed) { this._setState('closed'); return; }
      this.dispatchEvent(new CustomEvent('disconnect', { detail: { opened, code: e.code } }));
      this._scheduleReconnect(opened ? `closed (${e.code})` : 'cannot connect');
    };
    ws.onerror = () => { /* onclose follows */ };
  }

  _scheduleReconnect(reason) {
    const delay = this.backoff.next();
    this.stats.reconnects++;
    this._setState('reconnecting', { retryIn: delay, reason, at: performance.now() + delay * 1000 });
    this._timer(() => this.connect(), delay);
  }

  /** Reconnect now (e.g. after logging in again, or the user pressed retry). */
  reconnectNow() {
    this.backoff.reset();
    if (this.ws) { const ws = this.ws; this.ws = null; ws.close(); }
    this.connect();
  }

  close() {
    this._closed = true;
    this._clearTimers();
    if (this.ws) this.ws.close();
  }

  _ping() {
    if (!this.ws || this.ws.readyState !== 1) return;
    if (performance.now() - this.lastSeen > (this.pingInterval + this.pongTimeout) * 1000) {
      // nothing (not even a pong) for too long: the link is dead even if TCP has not noticed
      const ws = this.ws;
      this.ws = null;
      ws.close();
      this._scheduleReconnect('no answer to ping');
      return;
    }
    this._pingSent = { id: ++this._pingId, at: performance.now() / 1000 };
    this.send({ type: 'ping', id: this._pingId });
  }

  send(msg) {
    if (this.ws?.readyState === 1) { this.ws.send(JSON.stringify(msg)); return true; }
    return false;
  }

  /** Subscribe for as long as the caller needs it; returns the release function. */
  want(streams, options) {
    const release = this.subs.add(streams, options);
    this._sync();
    return () => { release(); this._sync(); };
  }

  _sync() {
    if (!this.ws || this.ws.readyState !== 1 || !this.hello) return;
    queueMicrotask(() => {
      for (const m of this.subs.diff(this.available)) this.send(m);
    });
  }

  _onMessage(data) {
    this.stats.messages++;
    this.lastSeen = performance.now();
    if (typeof data === 'string') {
      this.stats.bytes += data.length;
      let m;
      try { m = JSON.parse(data); } catch { return; }
      if (m.type === 'hello') {
        this.hello = m;
        this.available = m.streams || null;
        this.backoff.reset();
        this._setState('open', { hello: m });
        this._sync();
      } else if (m.type === 'pong') {
        this.pong = m;
        // round trip of our ping, for mapping the daemon's clock (pong.mono_us)
        if (this._pingSent?.id === m.id) m.sentAt = this._pingSent.at;
      }
      this.dispatchEvent(new CustomEvent('message', { detail: m }));
      return;
    }
    this.stats.bytes += data.byteLength;
    let f;
    try { f = parseFrame(data); } catch (err) { this.stats.badFrames++; return; }
    if (f.unknown) return;
    f.at = performance.now() / 1000;      // arrival (the audio jitter buffers measure against it)
    f.gap = this.seq.check(f);
    this.stats.gaps += f.gap;
    this.dispatchEvent(new CustomEvent('frame', { detail: f }));
  }
}
