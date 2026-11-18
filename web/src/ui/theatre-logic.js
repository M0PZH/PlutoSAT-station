// The theatre page's rules without the DOM (unit-tested in node): which
// pictures are shown, what the RX switch buttons say, the peek line of the
// selected slot, the keys and the remembered sheet position / tab.
import { RX_STATE_TEXT, lockStage } from './rx-state.js';
import { codeLabel, scanText, formatSymRate, formatOffset, formatBitrate } from '../freq.js';

export const SLOTS = 2;
export const SHEET_SNAPS = { hidden: 20, peek: 112, open: 0.54 };
export const SHEET_SNAPS_NARROW_PEEK = 150;   // px, phones
export const TABS = [
  ['receiver', 'Receiver'], ['settings', 'Receiver settings'], ['spectrum', 'Spectrum'], ['playback', 'Playback'], ['events', 'Events'],
];
export const PREFS_KEY = 'plutosat-theatre';
const PREF_DEFAULTS = { snap: 'peek', tab: 'receiver', bufferMode: 'auto', audioTarget: 120 };

/** Running flags of the slots from the store state. */
export const runningOf = (state) => Array.from({ length: SLOTS }, (_, i) => !!state[`rx${i}`]?.running);

/**
 * The slot to select on entering: the selected one, unless it is stopped
 * while another runs.
 */
export function entrySlot(slot, running) {
  if (running[slot]) return slot;
  const r = running.findIndex(Boolean);
  return r >= 0 ? r : slot;
}

/**
 * Which pictures are shown: the running slots (two pictures only when both
 * run), except what the user closed or opened with the RX switch
 * (`overrides[i]`: 'closed' | 'open' | null). The selected slot is always shown.
 */
export function stageVisible({ running, overrides = [], slot }) {
  const vis = running.map((r, i) => (overrides[i] === 'closed' ? false : overrides[i] === 'open' ? true : !!r));
  vis[slot] = true;
  return vis;
}

/** The user's overrides after a pick: where the shown pictures differ from the running slots. */
export function overridesFrom(visible, running) {
  return visible.map((v, i) => (v === !!running[i] ? null : v ? 'open' : 'closed'));
}

/** An RX switch button: dimmed when its picture is closed; the tooltip says what a press does (pickFrame). */
export function slotButton(i, { visible, selected, running, available = true, reason = '' }) {
  const count = visible.filter(Boolean).length;
  const what = !visible[i] ? `Show RX ${i}` : selected !== i ? `Select RX ${i}` : count > 1 ? `Close RX ${i}` : `RX ${i} is shown`;
  return {
    disabled: !available,
    dim: !visible[i],
    pressed: selected === i,
    running: !!running[i],
    title: !available ? reason : `${what}${running[i] ? '' : ' (stopped)'}`,
  };
}

/**
 * The sheet's peek line for a slot: the state badge, the lock step, MER
 * against the MODCOD's QEF threshold (`qef`, dB, from HamUI's dvbs2 table),
 * and either the receiver figures or, while searching, the scan text.
 */
export function peekLine(s, { slot, qef = null } = {}) {
  if (slot && !slot.available) {
    return { badge: ['Not available', ''], stage: 0, mer: null, items: [], scan: 'Not available in this bitstream' };
  }
  const [text, tone] = RX_STATE_TEXT[s?.state] ?? [s?.state ?? '—', ''];
  const locked = !!s?.locked;
  let mer = null;
  if (locked && Number.isFinite(s?.mer_db)) {
    const margin = Number.isFinite(qef) ? s.mer_db - qef : null;
    mer = {
      text: `MER ${s.mer_db.toFixed(1)} dB`,
      qef: margin == null ? '' : `QEF ${qef.toFixed(1)} dB · margin ${margin >= 0 ? '+' : '−'}${Math.abs(margin).toFixed(1)} dB`,
      tone: margin == null ? '' : margin < 0 ? 'tx' : margin < 1 ? 'warn' : 'rx',
      margin,
    };
  }
  let scan = null;
  if (s?.state === 'searching_modcod' && s.scan) scan = scanText(s.scan);
  else if (s?.state === 'error') scan = s.error || 'Error';
  else if (s?.state === 'lost' && s.modcod_auto) scan = `Lost lock; holding ${codeLabel(s.modcod, s.short)} before scanning again`;
  else if (s && !s.running) scan = 'Receiver stopped';
  const mc = s?.modcod ? codeLabel(s.modcod, s.short) : null;
  const items = scan ? [] : [
    ['modcod', 'MODCOD', mc ? `${mc}${s.modcod_auto ? ' (auto)' : ''} · pilots ${s.pilots ? 'on' : 'off'}` : '—'],
    ['sr', 'Symbol rate', s ? formatSymRate(s.sym_rate) : '—'],
    ['freq', 'Offset', formatOffset(s?.freq_hz)],
    ['ts', 'TS', locked ? formatBitrate(s.ts_bitrate) : '—'],
  ];
  return { badge: [text, tone], stage: lockStage(s), mer, items, scan };
}

/**
 * What a key press does on the theatre page, or null. Typing in a field and
 * modified keys do nothing. (I is the sheet's own key.)
 */
export function theatreKey(e) {
  if (e.altKey || e.ctrlKey || e.metaKey || e.defaultPrevented) return null;
  if (e.target?.closest?.('input, select, textarea, [contenteditable], [role="slider"]')) return null;
  if (e.key === 'Escape') return { act: 'leave' };
  const k = (e.key || '').toLowerCase();
  if (k === 'f') return { act: 'fullscreen' };
  if (/^[0-9]$/.test(k) && +k < SLOTS) return { act: 'pick', slot: +k };
  return null;
}

/** The remembered sheet position, tab and playback buffer (localStorage; defaults when blocked or corrupt). */
export function loadPrefs(storage = globalThis.localStorage) {
  let p = {};
  try { p = JSON.parse(storage?.getItem(PREFS_KEY)) || {}; } catch { p = {}; }
  const out = { ...PREF_DEFAULTS };
  if (p.snap in SHEET_SNAPS) out.snap = p.snap;
  if (TABS.some(([k]) => k === p.tab)) out.tab = p.tab;
  if (p.bufferMode === 'auto' || p.bufferMode === 'custom') out.bufferMode = p.bufferMode;
  if (Number.isFinite(p.audioTarget)) out.audioTarget = Math.max(40, Math.min(3000, Math.round(p.audioTarget)));
  return out;
}

export function savePrefs(prefs, storage = globalThis.localStorage) {
  try { storage?.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* storage blocked */ }
}
