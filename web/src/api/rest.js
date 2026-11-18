// REST client for plutosatd (docs/api.md section 2). Same origin; the
// session cookie (plutosat_session) is sent automatically.

export class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

let onUnauthorized = null;
/** Called when a request returns 401 (session expired or daemon restarted). */
export function setUnauthorizedHandler(fn) { onUnauthorized = fn; }

export async function request(method, path, body) {
  let res;
  try {
    res = await fetch(path, {
      method,
      credentials: 'same-origin',
      headers: body !== undefined ? { 'content-type': 'application/json' } : {},
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
  } catch (err) {
    throw new ApiError(0, `cannot reach the station (${err.message})`);
  }
  let data = null;
  const text = await res.text();
  if (text) {
    try { data = JSON.parse(text); } catch { data = { error: text }; }
  }
  if (!res.ok) {
    if (res.status === 401 && path !== '/api/login') onUnauthorized?.();
    throw new ApiError(res.status, data?.error || `${res.status} ${res.statusText}`);
  }
  return data;
}

/** The plan query (api.md 7.2): sym_rate, modcod, pilots, rolloff, audio_bps, audio_codec. */
export function planQuery(q) {
  const p = Object.entries(q).filter(([, v]) => v != null && v !== '').map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(typeof v === 'boolean' ? (v ? 'true' : 'false') : String(v))}`);
  return p.length ? `?${p.join('&')}` : '';
}

export const api = {
  info: () => request('GET', '/api/info'),
  session: () => request('GET', '/api/session'),
  login: (password) => request('POST', '/api/login', { password }),
  logout: () => request('POST', '/api/logout', {}),
  radio: () => request('GET', '/api/radio'),
  setRadio: (patch) => request('PUT', '/api/radio', patch),
  slots: () => request('GET', '/api/rx'),
  slot: (n) => request('GET', `/api/rx/${n}`),
  setSlot: (n, patch) => request('PUT', `/api/rx/${n}/config`, patch),
  start: (n) => request('POST', `/api/rx/${n}/start`),
  stop: (n) => request('POST', `/api/rx/${n}/stop`),
  stats: () => request('GET', '/api/stats'),
  spectrum: () => request('GET', '/api/spectrum'),
  setSpectrum: (patch) => request('PUT', '/api/spectrum', patch),
  nb: () => request('GET', '/api/nb'),
  nbSessions: () => request('GET', '/api/nb/sessions'),
  tx: (n) => request('GET', `/api/tx/${n}`),
  setTx: (n, patch) => request('PUT', `/api/tx/${n}/config`, patch),
  txOff: (n) => request('POST', `/api/tx/${n}/off`),
  txPlan: (q = {}) => request('GET', `/api/tx/plan${planQuery(q)}`),
  txPlanTable: (q = {}) => request('GET', `/api/tx/plan/table${planQuery(q)}`),
  recorder: () => request('GET', '/api/recorder'),
  setRecorder: (patch) => request('PUT', '/api/recorder', patch),
  recorderOvers: (q = {}) => request('GET', `/api/recorder/overs${planQuery(q)}`),
  deleteOver: (id) => request('DELETE', `/api/recorder/overs/${encodeURIComponent(id)}`),
  redemodOver: (id, shifts) => request('POST', `/api/recorder/overs/${encodeURIComponent(id)}/redemod`, shifts ? { shifts_hz: shifts } : {}),
};

/**
 * Offset between the daemon's monotonic clock (media `recv_us`, /api/info
 * `clock.mono_us`) and performance.now(). Each sample brackets the request;
 * the one with the shortest round trip wins (error <= RTT / 2).
 */
export class ServerClock {
  constructor() { this.offset = null; this.rtt = Infinity; this.at = 0; }
  /** Add a sample: t0/t1 = performance.now() seconds before/after, monoUs = the daemon's time. */
  sample(t0, t1, monoUs) {
    const rtt = t1 - t0;
    // older samples count for less: allow a slowly drifting offset
    const age = t1 - this.at;
    if (this.offset == null || rtt <= this.rtt + age * 1e-3) {
      this.offset = monoUs / 1e6 - (t0 + t1) / 2;
      this.rtt = rtt;
      this.at = t1;
    }
  }
  /** Daemon µs to performance.now() seconds, or null before the first sample. */
  toLocal(us) { return this.offset == null ? null : us / 1e6 - this.offset; }

  async measure() {
    const t0 = performance.now() / 1000;
    const info = await api.info();
    const t1 = performance.now() / 1000;
    if (info?.clock?.mono_us != null) this.sample(t0, t1, info.clock.mono_us);
    return info;
  }
}
