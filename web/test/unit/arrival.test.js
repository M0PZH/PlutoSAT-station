import { test } from 'node:test';
import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { smoothArrival } from '../../src/media/arrival.js';

const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const { ArrivalClock, PTS_HZ } = await import(resolve(hamui, 'src/js/media/index.js'));
const Smooth = smoothArrival(ArrivalClock);

// 20 fps, AUs arriving 50 ms apart; at 10 s a burst: frames 0.3 s late
// (behind a large key frame), then on time again. The hold: the longest time
// the shown frame (the newest one whose PTS is due) stays on screen.
function run(clock) {
  const fi = 0.05, holds = [];
  let shownTicks = null, since = 0;
  for (let t = 0; t < 30; t += 0.005) {
    // arrivals: frame k (DTS k * fi) comes in at k * fi + 0.02, the ones of 10.0 .. 10.3 s at 10.32
    const k = Math.round(t / fi);
    if (Math.abs(t - k * fi) < 0.0025) {
      const late = k * fi >= 10 && k * fi < 10.3;
      if (!late) clock.arrive(k * fi * PTS_HZ, t + 0.02);
      if (Math.abs(k * fi - 10.3) < 1e-9) for (let j = 10; j < 10.3; j += fi) clock.arrive(j * PTS_HZ, 10.32);
    }
    const pos = clock.ticksAt(t);
    if (pos == null) continue;
    const due = Math.floor(pos / PTS_HZ / fi + 1e-9) * fi;
    // a frame is there once it arrived
    const arrived = due >= 10 && due < 10.3 ? t >= 10.32 : t >= due + 0.02;
    // frames already shown are gone: a clock stepping back only waits
    if (arrived && (shownTicks == null || due > shownTicks + 1e-9)) { if (shownTicks != null) holds.push([t, t - since]); shownTicks = due; since = t; }
  }
  return holds;
}

test('smooth arrival clock: a late burst costs its lateness, not a jump of the whole margin', () => {
  const a = run(new ArrivalClock()), b = run(new Smooth());
  const maxAround = (h) => Math.max(...h.filter(([t]) => t > 10 && t < 12).map(([, d]) => d));
  const ha = maxAround(a), hb = maxAround(b);
  // ArrivalClock: the burst's lateness plus the 80 ms margin at once
  assert.ok(ha > hb + 0.06, `hamui ${ha.toFixed(3)} s vs smooth ${hb.toFixed(3)} s`);
  // afterwards both hold every frame for one interval (the slew of the margin is not visible as a hold)
  const late = (h) => h.filter(([t, d]) => t > 13 && d > 0.056).length;
  assert.equal(late(b), 0);
  assert.equal(late(a), 0);
});

test('smooth arrival clock: the margin comes back in, at most 4 % of the time', () => {
  const c = new Smooth();
  for (let k = 0; k < 200; k++) c.arrive(k * 0.05 * PTS_HZ, k * 0.05 + 0.02);
  const d0 = c.delay;
  const slack = c.arrive(200 * 0.05 * PTS_HZ, 200 * 0.05 + 0.02 + 0.3);   // 0.3 s after the others: late by the margin less
  assert.ok(slack < -0.2, `${slack}`);
  assert.ok(Math.abs(c.pending - (c.target - c.immediate)) < 1e-9, `owed: the margin less what is taken at once, ${c.pending}`);
  const d1 = c.delay;
  assert.ok(Math.abs(d1 - d0 - (-slack + c.immediate)) < 0.002, `taken at once: the lateness and decoding, ${(d1 - d0).toFixed(3)}`);
  let t = 200 * 0.05 + 0.32;
  for (let k = 201; k < 260; k++) { t += 0.05; c.arrive(k * 0.05 * PTS_HZ, t); }
  assert.ok(c.pending < 1e-6, 'all of the margin back after ~3 s');
  c.reset();
  assert.equal(c.pending, 0);
});

test('excess buffering recovers without jumping the video clock forward', () => {
  const c = new Smooth({ target: 0.12 });
  c.arrive(0, 0);
  c.delay = 0.9;
  let trims = 0;
  for (let k = 1; k < 400; k++) {
    const t = k * 0.04;
    const before = c.ticksAt(t), count = c.stats.trims;
    c.arrive(t * PTS_HZ, t);
    if (c.stats.trims !== count) {
      trims++;
      assert.ok(Math.abs(c.ticksAt(t) - before) < 1, 'trim must not skip video frames');
    }
  }
  assert.ok(trims > 0);
  assert.ok(c.delay < 0.9, 'excess delay recovers gradually');
});
