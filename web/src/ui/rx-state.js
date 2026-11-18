// Receive slot state wording shared by the Receiver card and the theatre
// page's peek line (no HamUI imports: unit-tested in node).

/** rx.status state -> [badge text, badge tone]. */
export const RX_STATE_TEXT = {
  idle: ['Stopped', ''], searching: ['Searching', 'warn'], searching_modcod: ['Searching MODCOD', 'warn'],
  acquiring: ['Acquiring', 'warn'], locked: ['Locked', 'rx'], lost: ['Lost lock', 'tx'], error: ['Error', 'tx'],
};

/** Lock step for a status: 0 search, 1 frame sync check, 2 decode, 3 TS, 4 = all done. */
export function lockStage(s) {
  if (!s || !s.running) return 0;
  if (s.state === 'locked') return s.ts_rate_pps > 0 ? 4 : 3;
  if (s.state === 'acquiring') return 2;
  if (s.fs_state === 'check') return 1;
  if (s.fs_state === 'locked') return 2;
  return 0;
}
