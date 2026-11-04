// What the FT8 / FT4 card says about the two decoders: this browser's
// (src/nb/ft8.js: your receiver's sound, in a worker) and the daemon's
// background decoder (api.md 6.5: its own channel or a user's session at
// its dial, on the station), whose decodes the list shows while this
// browser's decoder is off. Pure (unit-tested).
import { formatMHz } from '../freq.js';

/** The daemon's decoder from its ft8.status (store key ft8Daemon): null when it is not enabled. */
export function daemonDecoder(state) {
  const d = state.ft8Daemon;
  if (!d || !d.enabled || d.state === 'off') return null;
  const hz = d.downlink_hz ?? (d.freq_hz != null ? d.freq_hz + (state.lnbLo ?? 0) : null);
  return { state: d.state, mode: d.mode === 'FT4' ? 'FT4' : 'FT8', mhz: hz != null ? formatMHz(hz, 4) : null, decodes: d.decodes ?? 0, error: d.error ?? null };
}

/** Is the list showing the daemon's decodes (this browser's decoder off, the daemon's running)? */
export function showsDaemon(state) {
  return state.ft8Mode === 'off' && daemonDecoder(state)?.state === 'running';
}

/** The card's status line. */
export function ft8Status(state) {
  const m = state.ft8Mode, s = state.ft8Stats || {};
  if (m === 'off') {
    const d = daemonDecoder(state);
    if (!d) return 'off';
    const at = [d.mode, d.mhz].filter(Boolean).join(' ');
    if (d.state === 'running') return `station decoder · ${at} · ${d.decodes} decodes`;
    return `station decoder · ${at} · ${d.state}`;
  }
  if (state.ft8State === 'loading') return `${m} · loading the decoder…`;
  if (state.ft8State === 'error') return `${m} · error`;
  if (state.ft8State !== 'running') return `${m} · stopped`;
  return [m, 'in this browser', `${s.decodes ?? 0} decodes in ${s.slots ?? 0} slots`, s.ms != null ? `${s.ms} ms per slot` : null,
    s.clock === 'arrival' ? 'UTC from arrival times' : s.clock === 'daemon' ? 'UTC from the station stamps' : null].filter(Boolean).join(' · ');
}

/** The text over the "Decode FT8 / FT4" buttons while this browser's decoder is off. */
export function ft8OffText(state) {
  const own = 'your receiver\'s sound, decoded in this browser (USB, the 3 kHz filter is best)';
  const d = daemonDecoder(state);
  if (!d) return `Decoding is off. Decode ${own}:`;
  const at = [d.mode, d.mhz ? `at ${d.mhz} USB` : null].filter(Boolean).join(' ');
  if (d.state === 'running') {
    return `Showing the station's background decoder (${at}): it runs on the station, all the time, not on your receiver. `
      + `This browser's decoder is off. Decode ${own} instead:`;
  }
  const why = d.state === 'waiting' ? `is waiting for a USB receiver at ${d.mhz ?? 'its dial'}` : `is not decoding${d.error ? ` (${d.error})` : ''}`;
  return `The station's background decoder (${at}) ${why}. This browser's decoder is off. Decode ${own}:`;
}

/** The decode list's subtitle: where the decodes shown come from. */
export function listSubtitle(state, ownText) {
  if (showsDaemon(state)) { const d = daemonDecoder(state); return d.mhz ? `${d.mhz} USB · station decoder` : 'station decoder'; }
  return ownText;
}
