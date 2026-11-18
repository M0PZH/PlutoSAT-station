// The beacon lock's toolbar badge (api.md 6.7): hidden while the lock is
// off, "Beacon lock +12.3 Hz" while locked, the state otherwise.

const fmtHz = (hz) => `${hz >= 0 ? '+' : '−'}${Math.abs(hz).toFixed(1)} Hz`;

/** What the badge shows for a `beacon.status` (null: hidden). */
export function beaconBadge(st) {
  if (!st || !st.enabled) return null;
  const c = Number(st.correction_hz) || 0;
  const name = { lower: 'lower CW', centre: 'PSK', upper: 'upper CW', custom: 'custom' }[st.beacon] ?? st.beacon;
  const details = [`Beacon: ${name}`, `correction ${fmtHz(c)}`];
  if (st.snr_db != null) details.push(`SNR ${Number(st.snr_db).toFixed(0)} dB`);
  if (st.drift_hz_s != null) details.push(`drift ${Number(st.drift_hz_s).toFixed(2)} Hz/s`);
  if (st.error) details.push(st.error);
  const title = details.join(' · ');
  switch (st.state) {
    case 'locked': return { text: `Beacon lock ${fmtHz(c)}`, tone: 'rx', title };
    case 'holding': return { text: `Beacon holding ${fmtHz(c)}`, tone: 'warn', title };
    case 'locking':
    case 'searching': return { text: 'Beacon searching', tone: 'warn', title };
    default: return { text: `Beacon ${st.state ?? '?'}`, tone: 'tx', title };
  }
}
