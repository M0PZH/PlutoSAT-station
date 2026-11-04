// node --test js/ft8-slots.test.mjs   (node >= 18; no wasm needed)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { SlotCollector } from './ft8-slots.js';

const T0 = 1762250400; // 2025-11-04 10:00:00 UTC, a slot boundary (FT8 and FT4)

/** A collector that keeps what it hands over. */
function collector(period, o = {}) {
  const out = [];
  const c = new SlotCollector({ period, onSlot: (s) => out.push(s), ...o });
  return { c, out };
}

/**
 * Feeds `seconds` of audio from `t` in blocks of `blk` samples, the block
 * times summed up in floating point the way a capture loop does; sample i
 * carries the value (first + i) (exact in float32 below 2^24).
 */
function feed(c, { t, seconds, rate = 12000, blk = 360, first = 0, time = (k) => t + (k * blk) / rate }) {
  const n = Math.round(seconds * rate);
  for (let k = 0; k * blk < n; k++) {
    const m = Math.min(blk, n - k * blk);
    const s = new Float32Array(m);
    for (let i = 0; i < m; i++) s[i] = first + k * blk + i;
    c.push(s, rate, time(k));
  }
  return first + n;
}

test('epoch-magnitude time stamps: one slot per period, cut at the exact sample', () => {
  for (const [period, rate, blk] of [[15, 12000, 360], [15, 48000, 1024], [7.5, 12000, 360], [7.5, 44100, 4096], [7.5, 11025, 512]]) {
    const { c, out } = collector(period);
    // start 3.2 s before a boundary; the block times accumulate rounding error
    let acc = T0 - 3.2;
    const times = [];
    const total = Math.round((3.2 + 4 * period) * rate);
    for (let k = 0; k * blk < total; k++) { times.push(acc); acc += blk / rate; }
    feed(c, { t: T0 - 3.2, seconds: 3.2 + 4 * period, rate, blk, time: (k) => times[k] });
    // the partial slot before T0, then four full ones (the last one completes exactly at the end)
    assert.deepEqual(out.map((s) => s.slot), [T0 - period, T0, T0 + period, T0 + 2 * period, T0 + 3 * period], `${period} s at ${rate}`);
    for (const s of out.slice(1)) {
      // stream sample at the boundary (FT4 at an odd rate: the boundary of a
      // x.5 s slot is half a sample late, it is rounded down)
      const k = Math.floor(s.slot * rate) - Math.round((T0 - 3.2) * rate);
      assert.equal(s.samples[0], k, `slot ${s.slot - T0} at ${rate}: first sample`);
      const len = s.samples.length;
      assert.ok(Math.abs(len - period * rate) <= 1, `${len}`);
      assert.equal(s.samples[len - 1], k + len - 1);
      assert.equal(s.sampleRate, rate);
    }
    // the partial first slot: silence up to the start of the stream
    const p = out[0].samples, k0 = p.length - Math.round(3.2 * rate);
    assert.equal(p[k0 - 1], 0);
    assert.equal(p[k0], 0);       // the stream's first sample has the value 0 ...
    assert.equal(p[k0 + 1], 1);   // ... and is at 3.2 s before the boundary
  }
});

test('a time stamp one ulp before a boundary opens no extra slot', () => {
  const { c, out } = collector(15);
  const blk = 180000;  // one slot per block
  const b = T0 + 15;
  const early = b - 2.4e-7;     // the double just below the boundary at 1.7e9 s
  assert.ok(early < b && Math.floor(early / 15 + 1e-9) * 15 === T0, 'the old worker would put it into the slot before');
  c.push(new Float32Array(blk).fill(1), 12000, T0);
  c.push(new Float32Array(blk).fill(2), 12000, early);
  c.push(new Float32Array(blk).fill(3), 12000, b + 15);
  assert.deepEqual(out.map((s) => s.slot), [T0, T0 + 15, T0 + 30]);
  assert.ok(out[1].samples.every((v) => v === 2));
  // and as a first block (no stream position yet)
  const o2 = collector(15);
  o2.c.push(new Float32Array(blk).fill(2), 12000, early);
  assert.deepEqual(o2.out.map((s) => s.slot), [T0 + 15]);
});

test('times relative to UTC midnight (the web front end) give the same slots', () => {
  const base = Math.floor(T0 / 86400) * 86400;
  const { c, out } = collector(15);
  feed(c, { t: T0 - base - 1, seconds: 31 });
  assert.deepEqual(out.map((s) => s.slot + base), [T0 - 15, T0, T0 + 15]);
  assert.equal(out[1].samples[0], 12000);
});

test('jitter within the tolerance does not move the stream; a gap is silence', () => {
  const { c, out } = collector(15);
  // stamps up to 8 ms late
  feed(c, { t: T0, seconds: 15, time: (k) => T0 + (k * 360) / 12000 + ((k * 7) % 9) / 1000 });
  assert.equal(out.length, 1);
  for (let i = 0; i < 180000; i += 997) assert.equal(out[0].samples[i], i);
  // 100 ms lost in the next slot
  const { c: c2, out: o2 } = collector(15);
  c2.push(new Float32Array(12000).fill(1), 12000, T0);
  c2.push(new Float32Array(12000).fill(2), 12000, T0 + 1.1);
  c2.flush();
  const s = o2[0].samples;
  assert.equal(s[11999], 1);
  assert.equal(s[12000], 0);
  assert.equal(s[13199], 0);
  assert.equal(s[13200], 2);
  assert.equal(s[25199], 2);
  assert.equal(s[25200], 0);
});

test('a step back in time inside a slot overwrites from there; one into a finished slot is dropped', () => {
  const { c, out } = collector(15);
  c.push(new Float32Array(60000).fill(1), 12000, T0);          // 0 .. 5 s
  c.push(new Float32Array(24000).fill(2), 12000, T0 + 4.5);    // the clock stepped back 0.5 s
  c.flush();
  const s = out[0].samples;
  assert.equal(s[53999], 1);
  assert.equal(s[54000], 2);
  assert.equal(s[77999], 2);
  assert.equal(s[78000], 0, 'samples of before the step that are now in the future are cleared');
  // back across a boundary into a slot already handed over
  const { c: c2, out: o2 } = collector(15);
  feed(c2, { t: T0, seconds: 15.5 });                            // slot T0 done, T0 + 15 begun
  c2.push(new Float32Array(12000).fill(-1), 12000, T0 + 14.9);   // 1 s from 14.9: 0.1 s into slot T0 dropped
  c2.push(new Float32Array(180000 - 10800).fill(-2), 12000, T0 + 15.9);
  assert.deepEqual(o2.map((s) => s.slot), [T0, T0 + 15]);
  const t = o2[1].samples;
  assert.equal(t[0], -1);
  assert.equal(t[10799], -1);
  assert.equal(t[10800], -2);
  assert.equal(t[179999], -2);
});

test('the clock set back by more than maxBack: the stream starts over there', () => {
  const { c, out } = collector(15);
  feed(c, { t: T0 + 3600, seconds: 20 });            // an hour ahead
  feed(c, { t: T0, seconds: 15, first: 1000 });      // NTP stepped it back
  assert.deepEqual(out.map((s) => s.slot), [T0 + 3600, T0 + 3600 + 15, T0]);
  assert.equal(out[2].samples[0], 1000);
});

test('flush hands over a partial slot; a rate change starts over', () => {
  const { c, out } = collector(7.5);
  c.push(new Float32Array(1000).fill(1), 12000, T0 + 1);
  c.flush();
  assert.equal(out.length, 1);
  assert.equal(out[0].samples.length, 90000);
  assert.equal(out[0].samples[12000], 1);
  c.flush();                                          // nothing collected: nothing handed over
  assert.equal(out.length, 1);
  c.push(new Float32Array(48000).fill(2), 48000, T0 + 2);
  c.push(new Float32Array(1000).fill(3), 12000, T0 + 3);
  assert.equal(out.length, 2);
  assert.equal(out[1].sampleRate, 48000);
  assert.equal(out[1].samples.length, 360000);
  assert.equal(out[1].samples[96000], 2);
});
