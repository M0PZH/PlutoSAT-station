// The station's background recorder (api.md 6.6): its status and overs in
// the store (recStatus, recOvers: newest first), kept up to date from the
// WebSocket stream `recorder` while someone watches (RecorderFeed.want),
// and the formatting the Recordings card uses. The pure functions are
// unit-tested.
import { api } from '../api/rest.js';
import { formatMHz } from '../freq.js';

/** The over list with `over` added or replaced (newest first, at most `max`). */
export function mergeOver(list, over, max = 200) {
  const out = list.filter((o) => o.id !== over.id);
  out.push(over);
  out.sort((a, b) => (b.start ?? 0) - (a.start ?? 0));
  return out.slice(0, max);
}

const pad = (n) => String(n).padStart(2, '0');

/** UTC time of day "12:01:02" and date "2026-11-18" of a UTC second. */
export function utcParts(t) {
  const d = new Date(t * 1000);
  return { date: `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`, time: `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}` };
}

/** "9.8 s", "1:05" */
export function formatDuration(s) {
  if (s == null || !Number.isFinite(s)) return '—';
  if (s < 60) return `${s.toFixed(1)} s`;
  return `${Math.floor(s / 60)}:${pad(Math.round(s % 60))}`;
}

/** What the over's state column says. */
export function overState(o) {
  if (o.state === 'recording') return { text: 'recording', tone: 'live' };
  const p = o.post?.state ?? 'none';
  if (p === 'pending') return { text: 'decode pending', tone: 'wait' };
  if (p === 'running') return { text: 'decoding…', tone: 'wait' };
  if (p === 'failed') return { text: `failed${o.post.error ? `: ${o.post.error}` : ''}`, tone: 'error' };
  if (p === 'done') return { text: 'decoded', tone: 'ok' };
  return { text: 'recorded', tone: 'ok' };
}

/** One row of the list. */
export function overRow(o, lnbLo = 0) {
  const { date, time } = utcParts(o.signal_start || o.start);
  const i = o.info || {};
  const rade = o.mode === 'rade';
  const snr = rade ? i.snr_db?.median : null;
  const level = !rade ? i.level_dbfs?.mean : null;
  const off = rade ? i.freq_offset_hz?.first : null;
  return {
    id: o.id,
    date, time,
    recorder: o.recorder,
    mode: rade ? 'RADE' : String(o.mode || '').toUpperCase(),
    mhz: formatMHz(o.downlink_hz ?? (o.freq_hz + lnbLo), 4),
    duration: formatDuration(o.signal_s || o.duration_s),
    quality: snr != null ? `${snr.toFixed(1)} dB` : level != null ? `${level.toFixed(0)} dBFS` : '—',
    offset: off != null ? `${off >= 0 ? '+' : ''}${off.toFixed(1)} Hz` : '',
    eoo: !!i.eoo,
    state: overState(o),
    speech: rade && o.post?.state === 'done',
    audio: o.state === 'done',
  };
}

/** The status line of a recorder channel. */
export function channelLine(c, lnbLo = 0) {
  const mhz = formatMHz(c.downlink_hz ?? c.freq_hz + lnbLo, 4);
  const head = `${c.id} · ${c.mode === 'rade' ? 'RADE' : String(c.mode).toUpperCase()} ${mhz}`;
  if (!c.enabled) return `${head} · off`;
  if (c.state === 'error') return `${head} · error${c.error ? `: ${c.error}` : ''}`;
  if (c.state !== 'running') return `${head} · ${c.state}${c.error ? ` (${c.error})` : ''}`;
  const l = c.live || {};
  const rec = l.recording ? ` · recording ${formatDuration(l.recording.duration_s)}` : '';
  if (c.mode === 'rade') {
    return `${head} · ${l.sync ? `in sync, SNR ${Number(l.snr_db ?? 0).toFixed(1)} dB` : 'listening'}${rec}`;
  }
  const lev = l.level_dbfs != null && l.floor_dbfs != null ? `, ${Math.round(l.level_dbfs - l.floor_dbfs)} dB over the floor` : '';
  return `${head} · gate ${l.gate ?? '—'}${lev}${rec}`;
}

/** The file URL of an over (same origin: the session cookie authorises it). */
export const fileUrl = (id, name) => `/api/recorder/overs/${encodeURIComponent(id)}/files/${name}`;

/** Store plumbing: subscribes to `recorder` while wanted. */
export class RecorderFeed {
  constructor(station) {
    this.station = station;
    this.store = station.store;
    this.users = 0;
    this.release = null;
    this.store.set({ recStatus: null, recOvers: [] });
  }

  /** A watcher (the card): returns its release function. */
  want() {
    if (this.users++ === 0) {
      this.release = this.station.want(['recorder']);
      this.refresh().catch(() => {});
    }
    let done = false;
    return () => {
      if (done) return;
      done = true;
      if (--this.users === 0) { this.release?.(); this.release = null; }
    };
  }

  async refresh() {
    const [st, ov] = await Promise.all([api.recorder(), api.recorderOvers({ limit: 200 })]);
    this.store.set({ recStatus: st, recOvers: ov.overs ?? [] });
  }

  /** JSON from the socket; true when it was the recorder's. */
  onMessage(m) {
    switch (m.type) {
      case 'recorder.status': {
        const { type, ...s } = m;
        this.store.set({ recStatus: s });
        return true;
      }
      case 'recorder.over':
        if (m.over) this.store.set({ recOvers: mergeOver(this.store.state.recOvers, m.over) });
        return true;
      case 'recorder.deleted':
        this.store.set({ recOvers: this.store.state.recOvers.filter((o) => o.id !== m.id) });
        return true;
      default:
        return false;
    }
  }
}
