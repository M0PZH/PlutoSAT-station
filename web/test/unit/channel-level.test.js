import { test } from 'node:test';
import assert from 'node:assert/strict';
import { selectedChannelBand, measureChannelPeak, ChannelPeakTracker } from '../../src/measurement/channel-level.js';

const frame = (db = Array(8).fill(-100)) => ({ unit: 0, bins: 8, centreHz: 1000, binHz: 10, db: Float32Array.from(db) });
const band = (centreHz, bandwidthHz) => ({ ok: true, centreHz, bandwidthHz });

test('selected channel follows the selected slot, exact rate and roll-off without LNB mixing', () => {
  const state = { slot: 1, lnbLo: 9750e6, radio: { rx_lo_hz: 744.5e6 },
    rx1: { available: true, config: { offset_hz: -1e6, sym_rate: 333000, rolloff: 0.2 } },
    status1: { running: true, sym_rate_config: 333000, sym_rate: 333333 } };
  assert.deepEqual(selectedChannelBand(state), { ok: true, slot: 1, centreHz: 743.5e6, bandwidthHz: 399999.6 });
  assert.equal(selectedChannelBand({ ...state, rx1: { available: false } }).ok, false);
  assert.equal(selectedChannelBand({ ...state, radio: null }).ok, false);
});

test('channel peak uses contained bins and excludes adjacent pooled peaks', () => {
  const f = frame([-20, -90, -70, -60, -65, -80, -90, -25]);
  assert.equal(measureChannelPeak(f, band(995, 40)).peakDb, -60);
  assert.equal(measureChannelPeak(f, band(995, 40)).binsUsed, 4);
  assert.equal(measureChannelPeak(f, band(1000, 10)).peakDb, -65);
  assert.equal(measureChannelPeak(f, band(997, 3)).ok, false);
});

test('partial or absent coverage, invalid levels and incompatible units do not produce a reading', () => {
  assert.match(measureChannelPeak(frame(), band(960, 20)).reason, /partly/);
  assert.match(measureChannelPeak(frame(), band(1100, 20)).reason, /outside/);
  assert.equal(measureChannelPeak({ ...frame(), unit: 1 }, band(1000, 20)).ok, false);
  assert.equal(measureChannelPeak(frame([0, 0, 0, NaN, 0, 0, 0, 0]), band(995, 40)).ok, false);
  assert.equal(measureChannelPeak({ ...frame(), binHz: 0 }, band(1000, 20)).ok, false);
  assert.equal(measureChannelPeak(frame(), band(NaN, 20)).ok, false);
});

test('power smoothing is frame-rate independent; stale data and retuning reset the peak', () => {
  const run = step => {
    const t = new ChannelPeakTracker({ smoothingMs: 350 });
    t.push(-90, 0, 'a');
    for (let now = step; now <= 1000; now += step) t.push(-60, now, 'a');
    return t.read(1000).valueDb;
  };
  assert.ok(Math.abs(run(20) - run(100)) < 1e-10);
  const t = new ChannelPeakTracker({ smoothingMs: 0 });
  t.push(-60, 0, 'a'); t.push(-80, 100, 'a');
  assert.equal(t.read(100).bestDb, -60);
  t.resetPeak(); assert.ok(Math.abs(t.read(100).bestDb + 80) < 1e-10);
  assert.equal(t.read(2201), null);
  t.push(-95, 2300, 'a'); assert.ok(Math.abs(t.read(2300).bestDb + 95) < 1e-10);
  t.push(-100, 2400, 'b'); assert.ok(Math.abs(t.read(2400).bestDb + 100) < 1e-10);
});
