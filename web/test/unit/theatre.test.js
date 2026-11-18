import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pickFrame } from 'hamui/src/js/components/video-stage.js';
import {
  runningOf, entrySlot, stageVisible, overridesFrom, slotButton, peekLine, theatreKey, loadPrefs, savePrefs, PREFS_KEY,
} from '../../src/ui/theatre-logic.js';

/** What the theatre does on an RX switch press: HamUI's pick, then the overrides and the slot. */
function press(state, i) {
  const r = pickFrame({ visible: state.visible, selected: state.slot }, i);
  const overrides = overridesFrom(r.visible, state.running);
  // the app re-derives the pictures from the running slots, the overrides and the new slot
  const visible = stageVisible({ running: state.running, overrides, slot: r.selected });
  return { ...state, overrides, slot: r.selected, visible };
}

test('theatre: one picture per running slot, two only when both run; the selected one always shows', () => {
  assert.deepEqual(stageVisible({ running: [true, true], slot: 0 }), [true, true]);
  assert.deepEqual(stageVisible({ running: [true, false], slot: 0 }), [true, false]);
  assert.deepEqual(stageVisible({ running: [false, true], slot: 1 }), [false, true]);
  assert.deepEqual(stageVisible({ running: [false, false], slot: 1 }), [false, true]);
  assert.deepEqual(stageVisible({ running: [true, true], overrides: ['closed', null], slot: 1 }), [false, true]);
  assert.deepEqual(stageVisible({ running: [true, true], overrides: ['closed', null], slot: 0 }), [true, true], 'the selected slot overrides a close');
  assert.deepEqual(stageVisible({ running: [true, false], overrides: [null, 'open'], slot: 0 }), [true, true]);
});

test('theatre: entering selects a running slot when the selected one is stopped', () => {
  assert.equal(entrySlot(0, [true, true]), 0);
  assert.equal(entrySlot(1, [true, true]), 1);
  assert.equal(entrySlot(0, [false, true]), 1);
  assert.equal(entrySlot(1, [true, false]), 0);
  assert.equal(entrySlot(1, [false, false]), 1);
  assert.deepEqual(runningOf({ rx0: { running: true }, rx1: null }), [true, false]);
});

test('theatre: RX switch picks follow VideoStage.pick (select, close, reopen) and keep the slot in step', () => {
  let s = { running: [true, true], overrides: [null, null], slot: 0, visible: [true, true] };
  s = press(s, 1);                      // unselected -> select
  assert.deepEqual([s.slot, s.visible], [1, [true, true]]);
  s = press(s, 1);                      // selected again -> close it, the other is selected
  assert.deepEqual([s.slot, s.visible, s.overrides], [0, [true, false], [null, 'closed']]);
  s = press(s, 0);                      // the last picture cannot close
  assert.deepEqual([s.slot, s.visible], [0, [true, false]]);
  s = press(s, 1);                      // closed -> reopen and select
  assert.deepEqual([s.slot, s.visible, s.overrides], [1, [true, true], [null, null]]);
  // a stopped slot opened by hand stays until closed again; it is gone once
  // the picture is closed while the slot is still stopped
  let t = { running: [true, false], overrides: [null, null], slot: 0, visible: [true, false] };
  t = press(t, 1);
  assert.deepEqual([t.slot, t.visible, t.overrides], [1, [true, true], [null, 'open']]);
  t = press(t, 1);
  assert.deepEqual([t.slot, t.visible, t.overrides], [0, [true, false], [null, null]]);
});

test('theatre: RX switch buttons say what a press does and dim closed pictures', () => {
  const base = { visible: [true, true], selected: 0, running: [true, true] };
  assert.equal(slotButton(0, base).title, 'Close RX 0');
  assert.equal(slotButton(1, base).title, 'Select RX 1');
  assert.equal(slotButton(0, base).pressed, true);
  const one = { visible: [true, false], selected: 0, running: [true, true] };
  assert.equal(slotButton(0, one).title, 'RX 0 is shown');
  assert.deepEqual([slotButton(1, one).title, slotButton(1, one).dim], ['Show RX 1', true]);
  assert.equal(slotButton(1, { ...one, running: [true, false] }).title, 'Show RX 1 (stopped)');
  const na = slotButton(1, { ...one, available: false, reason: 'RX core 1.x has one slot' });
  assert.deepEqual([na.disabled, na.title], [true, 'RX core 1.x has one slot']);
});

test('theatre: peek line: state, lock step, MER against QEF with margin, figures or the scan text', () => {
  const locked = { running: true, state: 'locked', locked: true, ts_rate_pps: 300, mer_db: 8.94, modcod: 'qpsk2/3', modcod_auto: true, pilots: true,
    sym_rate: 333333, freq_hz: -1250, ts_bitrate: 437000 };
  const p = peekLine(locked, { qef: 3.1 });
  assert.deepEqual(p.badge, ['Locked', 'rx']);
  assert.equal(p.stage, 4);
  assert.equal(p.mer.text, 'MER 8.9 dB');
  assert.equal(p.mer.qef, 'QEF 3.1 dB · margin +5.8 dB');
  assert.equal(p.mer.tone, 'rx');
  assert.equal(p.scan, null);
  assert.deepEqual(Object.fromEntries(p.items.map(([k, , v]) => [k, v])),
    { modcod: 'QPSK 2/3 (auto) · pilots on', sr: '333.33 kS/s', freq: '−1.25 kHz', ts: '437 kbit/s' });
  assert.equal(peekLine({ ...locked, mer_db: 3.5 }, { qef: 3.1 }).mer.tone, 'warn');
  assert.equal(peekLine({ ...locked, mer_db: 2.5 }, { qef: 3.1 }).mer.qef, 'QEF 3.1 dB · margin −0.6 dB');
  assert.equal(peekLine({ ...locked, mer_db: 2.5 }, { qef: 3.1 }).mer.tone, 'tx');
  const scan = { index: 0, count: 2, pass: 1, modcod: 'qpsk2/3', pilots: true, dwell_s: 0.357, elapsed_s: 0.21, pls: true, detected: false,
    mode: 'headers', quiet_passes: 0, sweep_after: 3, last_decode: null };
  const s = peekLine({ running: true, state: 'searching_modcod', locked: false, scan });
  assert.deepEqual(s.badge, ['Searching MODCOD', 'warn']);
  assert.equal(s.mer, null);
  assert.equal(s.items.length, 0);
  assert.equal(s.scan, 'Searching PLS headers (pilots on/off): pilots on · 0.2 / 0.4 s');
  assert.equal(peekLine({ running: false, state: 'idle' }).scan, 'Receiver stopped');
  assert.equal(peekLine(null, { slot: { available: false } }).badge[0], 'Not available');
});

test('theatre: keys (Esc, F, 0 / 1), not while typing or with modifiers', () => {
  const k = (key, extra = {}) => theatreKey({ key, target: { closest: () => null }, ...extra });
  assert.deepEqual(k('Escape'), { act: 'leave' });
  assert.deepEqual(k('f'), { act: 'fullscreen' });
  assert.deepEqual(k('F'), { act: 'fullscreen' });
  assert.deepEqual(k('1'), { act: 'pick', slot: 1 });
  assert.equal(k('2'), null);
  assert.equal(k('i'), null, 'I is the sheet\'s own key');
  assert.equal(k('f', { ctrlKey: true }), null);
  assert.equal(k('0', { target: { closest: () => ({}) } }), null);
  assert.equal(k('0', { defaultPrevented: true }), null);
});

test('theatre: sheet position and tab are remembered; bad or blocked storage gives the defaults', () => {
  const mem = new Map();
  const storage = { getItem: (k) => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v) };
  assert.deepEqual(loadPrefs(storage), { snap: 'peek', tab: 'receiver', bufferMode: 'auto', audioTarget: 120 });
  savePrefs({ snap: 'open', tab: 'spectrum', bufferMode: 'custom', audioTarget: 400 }, storage);
  assert.deepEqual(loadPrefs(storage), { snap: 'open', tab: 'spectrum', bufferMode: 'custom', audioTarget: 400 });
  mem.set(PREFS_KEY, '{"snap":"huge","tab":"nope","audioTarget":99999}');
  assert.deepEqual(loadPrefs(storage), { snap: 'peek', tab: 'receiver', bufferMode: 'auto', audioTarget: 3000 });
  mem.set(PREFS_KEY, '{not json');
  assert.equal(loadPrefs(storage).snap, 'peek');
  const blocked = { getItem: () => { throw new Error('SecurityError'); }, setItem: () => { throw new Error('SecurityError'); } };
  assert.equal(loadPrefs(blocked).tab, 'receiver');
  savePrefs({ snap: 'open' }, blocked);  // no throw
});
