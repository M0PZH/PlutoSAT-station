import { test } from 'node:test';
import assert from 'node:assert/strict';
import { AutoLevels, frameStats, waterfallLevels, loadLevels, saveLevels, shiftRef, nextRange, planOverlaps, RANGES } from '../../src/ui/levels.js';

/** A frame: noise at `floor` (+-2 dB) and a carrier `peak` dB at bin 300. */
function frame(n, floor, peak = null) {
  const db = new Float32Array(n);
  for (let i = 0; i < n; i++) db[i] = floor + ((i * 7919) % 41) / 10 - 2;
  if (peak != null) for (let i = 295; i < 305; i++) db[i] = peak;
  return db;
}

test('frameStats: noise floor (20th percentile) and the strongest bin', () => {
  const s = frameStats(frame(4096, -100, -45));
  assert.ok(s.floor > -102 && s.floor < -99, `floor ${s.floor}`);
  assert.equal(s.peak, -45);
  assert.equal(frameStats(new Float32Array(0)), null);
});

test('AutoLevels: bottom 10 dB under the noise, top over the strongest signal, in 5 dB steps', () => {
  const a = new AutoLevels({ minRange: 50 });
  let t = 0;
  assert.equal(a.push(frame(2048, -100, -45), t), true);
  const [b, top] = a.levels;
  assert.ok(b % 5 === 0 && top % 5 === 0, `${b} ${top}`);
  assert.ok(b <= -110 && b > -116, `bottom ${b}`);
  assert.ok(top >= -40 && top <= -35, `top ${top}`);
  // the same picture: no change (the waterfall would repaint its history)
  for (let k = 1; k < 60; k++) assert.equal(a.push(frame(2048, -100, -45), (t += 33)), false);
  // a strong signal appears: the top follows at once (no clipping)
  a.push(frame(2048, -100, -20), (t += 33));
  assert.ok(a.levels[1] >= -15, `top ${a.levels[1]}`);
  // it goes: the top comes down slowly (3 dB/s), not at the next frame
  a.push(frame(2048, -100), (t += 33));
  assert.ok(a.levels[1] >= -15);
  for (let k = 0; k < 30 * 20; k++) a.push(frame(2048, -100), (t += 33));
  // noise only: the minimum range over the noise (8 dB hysteresis on the way down)
  assert.equal(a.levels[0], -115);
  assert.ok(a.levels[1] >= -60 && a.levels[1] <= -50, `top ${a.levels[1]}`);
  // only noise from the start: at least minRange
  const q = new AutoLevels({ minRange: 40 });
  q.push(frame(512, -80), 0);
  assert.ok(q.levels[1] - q.levels[0] >= 40);
  assert.ok(q.levels[0] <= -90);
});

test('the waterfall colour map follows the spectrum range', () => {
  assert.deepEqual(waterfallLevels(-110, -40), [-103, -48]);
  assert.deepEqual(waterfallLevels(-125, -65), [-119, -72]);
});

test('manual levels: 5 dB reference steps, the offered ranges, kept per view (storage errors ignored)', () => {
  assert.equal(shiftRef(-40, 1), -35);
  assert.equal(shiftRef(-42, -1), -45);
  assert.equal(shiftRef(15, 3), 20);
  assert.equal(nextRange(70, 1), 80);
  assert.equal(nextRange(70, -1), 60);
  assert.equal(nextRange(RANGES.at(-1), 1), RANGES[0]);
  const mem = new Map();
  const storage = { getItem: (k) => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v) };
  assert.deepEqual(loadLevels('nb-zoom', { ref: -75, range: 60 }, storage), { auto: true, ref: -75, range: 60 });
  saveLevels('nb-zoom', { auto: false, ref: -90, range: 40 }, storage);
  saveLevels('nb-overview', { auto: true, ref: -65, range: 60 }, storage);
  assert.deepEqual(loadLevels('nb-zoom', { ref: -75, range: 60 }, storage), { auto: false, ref: -90, range: 40 });
  assert.equal(loadLevels('nb-overview', { ref: -65, range: 60 }, storage).auto, true);
  mem.set('plutosat-levels', '{not json');
  assert.deepEqual(loadLevels('nb-zoom', { ref: -75, range: 65 }, storage), { auto: true, ref: -75, range: 60 });
  const broken = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } };
  assert.doesNotThrow(() => saveLevels('x', { auto: true, ref: -40, range: 70 }, broken));
  assert.equal(loadLevels('x', { ref: -40, range: 70 }, broken).ref, -40);
});

test('the channel strip: shown only when the plan has something in the span', () => {
  const plan = { all: [{ hz: 10491.5e6, width: 1e6 }], regions: [{ from: 10491e6, to: 10499e6 }] };
  assert.equal(planOverlaps(plan, 10488.5e6, 12e6), true);
  assert.equal(planOverlaps(plan, 12148.25e6, 12e6), false);
  assert.equal(planOverlaps(null, 0, 1), false);
});
