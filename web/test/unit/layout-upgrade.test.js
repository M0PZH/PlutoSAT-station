import { test } from 'node:test';
import assert from 'node:assert/strict';
import { addWidgetOnce } from '../../src/ui/layout-upgrade.js';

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
