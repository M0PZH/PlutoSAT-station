// The DATV transmit uplink (docs/api.md section 7.3): the binary messages
// the browser sends on /ws/tx (kinds 16 video, 17 audio, 32-byte header)
// and TxLink, the /ws/tx connection (requests with replies, heartbeats,
// tx.status / tx.state / tx.rate / tx.keyframe from the daemon).
//
// The framing helpers are pure (node tests); TxLink needs a WebSocket.
import { Backoff } from '../api/socket.js';

export const UP_KIND = Object.freeze({ VIDEO: 16, AUDIO: 17 });
export const UP_HEADER = 32;
export const UP_FLAG_KEY = 1;
/** Codec ids of section 3.4 (0 = as declared in tx.stream). */
export const UP_CODEC = Object.freeze({ h264: 1, h265: 2, av1: 3, aac: 16, opus: 19 });

/**
 * One uplink message: the 32-byte header and the payload.
 * @param {number} kind  UP_KIND.VIDEO | UP_KIND.AUDIO
 * @param {{seq:number, timestampUs:number, durationUs?:number, key?:boolean, codec?:string, slot?:number}} h
 * @param {Uint8Array} payload
 * @returns {Uint8Array}
 */
export function upMessage(kind, h, payload) {
  const out = new Uint8Array(UP_HEADER + payload.byteLength);
  const dv = new DataView(out.buffer);
  dv.setUint8(0, 1);
  dv.setUint8(1, kind);
  dv.setUint8(2, h.slot ?? 0);
  dv.setUint8(3, h.key ? UP_FLAG_KEY : 0);
  dv.setUint16(4, UP_HEADER, true);
  dv.setUint16(6, UP_CODEC[h.codec] ?? 0, true);
  dv.setUint32(8, h.seq >>> 0, true);
  dv.setUint32(12, 0, true);
  dv.setBigInt64(16, BigInt(Math.round(h.timestampUs)), true);
  dv.setUint32(24, Math.max(0, Math.min(0xffffffff, Math.round(h.durationUs ?? 0))), true);
  dv.setUint32(28, 0, true);
  out.set(payload, UP_HEADER);
  return out;
}

/** The header fields back (for the tests and the console). */
export function parseUpHeader(buf) {
  const b = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
  const dv = new DataView(b.buffer, b.byteOffset, b.byteLength);
  const H = dv.getUint16(4, true);
  return {
    version: dv.getUint8(0), kind: dv.getUint8(1), slot: dv.getUint8(2), key: !!(dv.getUint8(3) & UP_FLAG_KEY),
    headerLength: H, codecId: dv.getUint16(6, true), seq: dv.getUint32(8, true),
    timestampUs: Number(dv.getBigInt64(16, true)), durationUs: dv.getUint32(24, true), payload: b.subarray(H),
  };
}

/** Bytes (ArrayBuffer, a view, or null) -> base64, for tx.stream descriptions. */
export function toBase64(data) {
  if (!data) return null;
  const b = data instanceof Uint8Array ? data : ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
  if (!b.byteLength) return null;
  let s = '';
  for (let i = 0; i < b.length; i += 0x8000) s += String.fromCharCode.apply(null, b.subarray(i, i + 0x8000));
  return btoa(s);
}

/** The tx.stream declaration for the encoders' codecs (descriptions as base64, or null). */
export function streamDecl({ video, audio }) {
  const m = { type: 'tx.stream' };
  if (video) m.video = { codec: video.codec, description: toBase64(video.description) };
  if (audio) m.audio = { codec: audio.codec, sample_rate: audio.sampleRate ?? 48000, channels: audio.channels ?? 1, description: toBase64(audio.description) };
  return m;
}

/** Per-kind sequence numbers (+1 per message, u32). */
export class UpSeq {
  constructor() { this.v = 0; this.a = 0; }
  next(kind) {
    if (kind === UP_KIND.VIDEO) { const s = this.v; this.v = (this.v + 1) >>> 0; return s; }
    const s = this.a; this.a = (this.a + 1) >>> 0; return s;
  }
}

/**
 * The /ws/tx connection. Events: 'open' (tx.hello), 'close', 'message'
 * (every JSON message), 'status', 'state', 'rate', 'keyframe', 'config',
 * 'error' (unsolicited errors, e.g. not_controller), 'link' ({state}).
 * With `prefix: 'nbtx'` the same for the narrowband uplink /ws/nbtx
 * (nbtx.hello, nbtx.heartbeat, nbtx.status ...; section 8.3).
 *
 *   const link = new TxLink({ url: '/ws/tx' });
 *   link.connect();
 *   const armed = await link.request('tx.arm');      // rejects with the daemon's error {code, message}
 *   link.startHeartbeat();  link.sendBinary(msg);  link.close();
 */
export class TxLink extends EventTarget {
  constructor({ url = '/ws/tx', prefix = 'tx', heartbeatMs = 750, requestTimeoutMs = 8000, reconnect = true, WebSocketImpl = globalThis.WebSocket } = {}) {
    super();
    Object.assign(this, { url, prefix, heartbeatMs, requestTimeoutMs, reconnect, WebSocketImpl });
    this.ws = null;
    this.state = 'idle';           // idle | connecting | open | reconnecting | closed
    this.hello = null;
    this.id = 1;
    this.pending = new Map();      // id -> {resolve, reject, timer, type}
    this.backoff = new Backoff({ base: 1, max: 10 });
    this.stats = { sentBytes: 0, sentMessages: 0, heartbeats: 0, lastPongRtt: null };
    this._hb = 0;
    this._retry = 0;
    this._wanted = false;
  }

  _emit(type, detail) { this.dispatchEvent(new CustomEvent(type, { detail })); }
  _setState(state, extra = {}) { this.state = state; this._emit('link', { state, ...extra }); }

  get isOpen() { return this.ws?.readyState === 1 && !!this.hello; }
  /** Bytes queued in the browser's socket buffer (uplink congestion). */
  get buffered() { return this.ws?.bufferedAmount ?? 0; }

  connect() {
    this._wanted = true;
    clearTimeout(this._retry);
    if (this.ws && this.ws.readyState <= 1) return;
    const u = new URL(this.url, globalThis.location?.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    this._setState('connecting');
    let ws;
    try { ws = new this.WebSocketImpl(u); } catch (err) { this._scheduleReconnect(String(err)); return; }
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    let opened = false;
    ws.onopen = () => { opened = true; };
    ws.onmessage = (e) => this._onMessage(e.data);
    ws.onclose = (e) => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.hello = null;
      this.stopHeartbeat();
      for (const [, p] of this.pending) { clearTimeout(p.timer); p.reject(Object.assign(new Error('the uplink connection closed'), { code: 'disconnected' })); }
      this.pending.clear();
      this._emit('close', { opened, code: e.code });
      if (this._wanted && this.reconnect) this._scheduleReconnect(opened ? `closed (${e.code})` : e.code === 1006 ? 'cannot connect (admin login needed?)' : 'cannot connect');
      else this._setState('closed');
    };
    ws.onerror = () => { /* onclose follows */ };
  }

  _scheduleReconnect(reason) {
    const d = this.backoff.next();
    this._setState('reconnecting', { reason, retryIn: d });
    this._retry = setTimeout(() => this.connect(), d * 1000);
  }

  close() {
    this._wanted = false;
    clearTimeout(this._retry);
    this.stopHeartbeat();
    if (this.ws) { const ws = this.ws; ws.close(); }
    else this._setState('closed');
  }

  send(msg) {
    if (this.ws?.readyState !== 1) return false;
    this.ws.send(JSON.stringify(msg));
    return true;
  }

  sendBinary(buf) {
    if (this.ws?.readyState !== 1) return false;
    this.ws.send(buf);
    this.stats.sentBytes += buf.byteLength;
    this.stats.sentMessages++;
    return true;
  }

  /** A request with an id; resolves with the reply (request_id = id), rejects with the daemon's error. */
  request(type, body = {}) {
    return new Promise((resolve, reject) => {
      if (!this.isOpen) { reject(Object.assign(new Error('the uplink is not connected'), { code: 'disconnected' })); return; }
      const id = this.id++;
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(Object.assign(new Error(`${type}: no reply from the station`), { code: 'timeout' }));
      }, this.requestTimeoutMs);
      this.pending.set(id, { resolve, reject, timer, type, at: globalThis.performance?.now() ?? Date.now() });
      this.send({ ...body, type, id });
    });
  }

  startHeartbeat() {
    if (this._hb) return;
    const beat = () => { if (this.send({ type: `${this.prefix}.heartbeat` })) this.stats.heartbeats++; };
    beat();
    this._hb = setInterval(beat, this.heartbeatMs);
  }

  stopHeartbeat() { clearInterval(this._hb); this._hb = 0; }
  get heartbeating() { return !!this._hb; }

  _onMessage(data) {
    if (typeof data !== 'string') return;
    let m;
    try { m = JSON.parse(data); } catch { return; }
    const rid = m.request_id ?? (m.type === 'error' ? m.id : m.type === 'pong' ? m.id : undefined);
    if (rid != null && this.pending.has(rid)) {
      const p = this.pending.get(rid);
      this.pending.delete(rid);
      clearTimeout(p.timer);
      if (m.type === 'pong') this.stats.lastPongRtt = (globalThis.performance?.now() ?? Date.now()) - p.at;
      if (m.type === 'error') p.reject(Object.assign(new Error(m.message || m.code || 'error'), { code: m.code, reply: m }));
      else p.resolve(m);
      this._emit('message', m);
      return;
    }
    const p = `${this.prefix}.`;
    switch (typeof m.type === 'string' && m.type.startsWith(p) ? `tx.${m.type.slice(p.length)}` : m.type) {
      case 'tx.hello':
        this.hello = m;
        this.backoff.reset();
        this._setState('open', { hello: m });
        this._emit('open', m);
        break;
      case 'tx.status': this._emit('status', m); break;
      case 'tx.state': this._emit('state', m); break;
      case 'tx.rate': this._emit('rate', m); break;
      case 'tx.keyframe': this._emit('keyframe', m); break;
      case 'tx.config': this._emit('config', m); break;
      case 'error': this._emit('error', m); break;
      default: break;
    }
    this._emit('message', m);
  }
}
