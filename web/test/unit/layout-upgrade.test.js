import { test } from 'node:test';
import assert from 'node:assert/strict';
import { addWidgetOnce, migrateBufferMode } from '../../src/ui/layout-upgrade.js';

const memory = (init = {}) => {
  const m = new Map(Object.entries(init));
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => m.set(k, v), m };
};
const layout = (items) => JSON.stringify({ version: 1, items });

test('a saved custom playback buffer without a mode becomes Custom; others are left alone', () => {
  const s = memory({ k: layout([
    { id: 'a', type: 'datv-video', size: 'L', options: { audioTarget: 2000, stats: true } },
    { id: 'b', type: 'tx-preview', size: 'L', options: { audioTarget: 400 } },
    { id: 'c', type: 'datv-video', size: 'L', options: { audioTarget: 120 } },
    { id: 'd', type: 'datv-video', size: 'L', options: { audioTarget: 500, bufferMode: 'auto' } },
    { id: 'e', type: 'datv-status', size: 'L', options: { audioTarget: 500 } },
    { id: 'f', type: 'datv-video', size: 'L' },
  ]) });
  assert.equal(migrateBufferMode('k', s), true);
  const items = JSON.parse(s.m.get('k')).items;
  assert.deepEqual(items.map((i) => i.options?.bufferMode ?? null), ['custom', 'custom', null, 'auto', null, null]);
  assert.equal(items[0].options.audioTarget, 2000);
  assert.equal(migrateBufferMode('k', s), false, 'runs once in effect');
});

test('missing, corrupt or blocked storage is harmless', () => {
  assert.equal(migrateBufferMode('none', memory()), false);
  assert.equal(migrateBufferMode('k', memory({ k: '{bad' })), false);
  assert.equal(migrateBufferMode('k', { getItem: () => { throw new Error('blocked'); } }), false);
});

function storage(initial) {
  const map = new Map(Object.entries(initial));
  return { getItem: k => map.get(k) ?? null, setItem: (k,v) => map.set(k,v) };
}

test('layout upgrade preserves existing cards and inserts a new widget just once', () => {
  const original = [{ id: 'spec', type: 'spectrum', options: { minDb: -120 } }, { id: 'video', type: 'video' }];
  const s = storage({ layout: JSON.stringify({ version: 1, items: original }) });
  addWidgetOnce('layout', 'level', { after: 'spectrum', size: 'XS' }, s);
  let saved = JSON.parse(s.getItem('layout'));
  assert.deepEqual(saved.items.map(x => x.type), ['spectrum', 'level', 'video']);
  assert.deepEqual(saved.items[0], original[0]);
  assert.equal(saved.items[1].size, 'XS');
  saved.items.splice(1, 1); // a user explicitly removes the new card
  s.setItem('layout', JSON.stringify(saved));
  addWidgetOnce('layout', 'level', { after: 'spectrum' }, s);
  assert.deepEqual(JSON.parse(s.getItem('layout')), saved);
});

test('new layouts use application defaults; existing widgets are not duplicated', () => {
  const s = storage({});
  addWidgetOnce('new', 'level', {}, s);
  assert.equal(s.getItem('new'), null);
  s.setItem('layout', JSON.stringify({ items: [{ type: 'level' }] }));
  addWidgetOnce('layout', 'level', {}, s);
  assert.equal(JSON.parse(s.getItem('layout')).items.length, 1);
  s.setItem('bad', '{');
  assert.doesNotThrow(() => addWidgetOnce('bad', 'level', {}, s));
  assert.equal(s.getItem('bad'), '{');
});
