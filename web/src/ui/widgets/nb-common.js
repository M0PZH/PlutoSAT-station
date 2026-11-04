// Helpers shared by the narrowband widgets.
import { rfPassband, modeLabel } from '../../nb/tuning.js';

/**
 * Who a session belongs to, for display. The daemon names sessions only by
 * their WebSocket connection (`client`); there are no user names (one shared
 * user password), so the others are "user #7".
 */
export function receiverName(s, myClient) {
  if (s.client != null && s.client === myClient) return 'you';
  return s.name ?? s.callsign ?? `user #${s.client ?? s.id}`;
}

/** The other users' receivers (GET /api/nb sessions, polled), with their IF passbands. */
export function otherReceivers(state) {
  const mine = state.nbSession?.id, me = state.client;
  return (state.nbTable?.sessions || [])
    .filter((s) => s.id !== mine && (me == null || s.client !== me))
    .map((s) => ({
      id: s.id, client: s.client, channel: s.channel, mode: s.mode, filter: s.filter_hz,
      freq: s.freq_hz, downlink: s.downlink_hz,
      passband: s.passband_hz ?? rfPassband(s.mode, s.filter_hz).map((x) => x + s.freq_hz),
      name: receiverName(s, me),
    }));
}

/**
 * Receivers as HamUI scope markers (downlink Hz): {hz: the dial, passband
 * relative to it, label}. The other users' are `dim` (grey, dashed); with
 * `own`, this browser's receiver comes first as an `own` marker (accent,
 * shaded, its label in the top row).
 */
export function receiverMarkers(state, { own = false, others = true } = {}) {
  const lnb = state.lnbLo, out = [];
  // the FT8 / FT4 decode selected in a decode list: its signal (tone 0 and
  // the 8 / 4 tones above it), in the default marker colour
  const sel = state.ft8Selected;
  if (sel?.rfHz != null) out.push({ hz: sel.rfHz, passband: [0, sel.mode === 'FT4' ? 83 : 50], label: sel.call || sel.from || sel.message?.split(' ')[1] || 'FT8' });
  const w = state.nbWant;
  if (own && state.nbSession && w?.freq_hz) {
    out.push({ hz: w.freq_hz + lnb, passband: rfPassband(w.mode, w.filter_hz, w.cw_pitch_hz), label: `You · ${modeLabel(w.mode)}`, own: true });
  }
  if (others) {
    for (const r of otherReceivers(state)) {
      out.push({ hz: r.freq + lnb, passband: [r.passband[0] - r.freq, r.passband[1] - r.freq], label: `${r.name} · ${modeLabel(r.mode)}`, dim: true });
    }
  }
  return out;
}

/**
 * The channel table for display: one row per user channel (session, free or
 * reserved by a background decoder) from GET /api/nb.
 */
export function channelRows(state) {
  const t = state.nbTable;
  if (!t) return [];
  const byId = new Map((t.sessions || []).map((s) => [s.id, s]));
  return (t.channel_table || []).filter((c) => c.state !== 'overview' && c.state !== 'off').map((c) => {
    const s = c.session != null ? byId.get(c.session) : null;
    return {
      channel: c.channel, state: c.state,
      who: s ? receiverName(s, state.client) : c.owner?.kind === 'background' ? `${c.owner.name ?? 'decoder'} (background)` : c.state === 'free' ? '—' : c.owner?.name ?? c.state,
      mine: !!s && s.client === state.client,
      session: s ?? null,
    };
  });
}
