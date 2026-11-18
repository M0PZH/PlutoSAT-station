import { test } from 'node:test';
import assert from 'node:assert/strict';
import { migrateBufferMode } from '../../src/ui/layout-upgrade.js';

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
