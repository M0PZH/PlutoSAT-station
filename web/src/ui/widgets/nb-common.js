// Helpers shared by the narrowband widgets.
import { rfPassband } from '../../nb/tuning.js';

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
