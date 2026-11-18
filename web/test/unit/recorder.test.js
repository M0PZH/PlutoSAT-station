// The Recordings card's model (src/nb/recorder.js).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mergeOver, overRow, overState, channelLine, formatDuration, utcParts, fileUrl, RecorderFeed } from '../../src/nb/recorder.js';

const rade = {
  id: '20261118T120102.345Z-rade', recorder: 'rade', mode: 'rade', state: 'done', start: 1794974102.345, signal_start: 1794974104.3,
  duration_s: 13.3, signal_s: 9.84, freq_hz: 739640000, downlink_hz: 10489640000,
  info: { frames: 82, snr_db: { median: 6.54 }, freq_offset_hz: { first: -3.04 }, eoo: true },
  post: { state: 'done', info: { speech_s: 9.8 } },
};

test('over rows', () => {
  const r = overRow(rade, 9750e6);
  assert.equal(r.time, '03:55:04');
  assert.equal(r.date, '2026-11-18');
  assert.equal(r.mode, 'RADE');
  assert.equal(r.mhz, '10489.6400');
  assert.equal(r.duration, '9.8 s');
  assert.equal(r.quality, '6.5 dB');
  assert.equal(r.offset, '-3.0 Hz');
  assert.deepEqual(r.state, { text: 'decoded', tone: 'ok' });
  assert.ok(r.speech && r.audio && r.eoo);
  const ssb = overRow({ ...rade, mode: 'usb', downlink_hz: undefined, info: { level_dbfs: { mean: -84.2 } }, post: { state: 'none' } }, 9750e6);
  assert.equal(ssb.mode, 'USB');
  assert.equal(ssb.mhz, '10489.6400');
  assert.equal(ssb.quality, '-84 dBFS');
  assert.equal(ssb.speech, false);
  assert.equal(overState({ state: 'recording', post: { state: 'none' } }).text, 'recording');
  assert.equal(overState({ state: 'done', post: { state: 'pending' } }).text, 'decode pending');
  assert.equal(overState({ state: 'done', post: { state: 'failed', error: 'x' } }).text, 'failed: x');
  assert.equal(formatDuration(65.2), '1:05');
  assert.equal(utcParts(0).time, '00:00:00');
  assert.equal(fileUrl('a b', 'speech.wav'), '/api/recorder/overs/a%20b/files/speech.wav');
});

test('merging and the feed', () => {
  const a = { id: 'a', start: 10 }, b = { id: 'b', start: 20 };
  let l = mergeOver([], a);
  l = mergeOver(l, b);
  assert.deepEqual(l.map((o) => o.id), ['b', 'a']);
  l = mergeOver(l, { ...a, state: 'done' });
  assert.equal(l.length, 2);
  assert.equal(l[1].state, 'done');
  const state = {};
  const store = { state, set(p) { Object.assign(state, p); } };
  const f = new RecorderFeed({ store, want: () => () => {} });
  assert.equal(f.onMessage({ type: 'recorder.over', over: b }), true);
  assert.equal(f.onMessage({ type: 'recorder.over', over: a }), true);
  assert.deepEqual(state.recOvers.map((o) => o.id), ['b', 'a']);
  f.onMessage({ type: 'recorder.deleted', id: 'b' });
  assert.deepEqual(state.recOvers.map((o) => o.id), ['a']);
  f.onMessage({ type: 'recorder.status', channels: [], store: {} });
  assert.deepEqual(state.recStatus, { channels: [], store: {} });
  assert.equal(f.onMessage({ type: 'ft8.status' }), false);
});

test('channel lines', () => {
  const c = { id: 'rade', mode: 'rade', enabled: true, state: 'running', downlink_hz: 10489640000, live: { sync: true, snr_db: 5.25, recording: { duration_s: 4.2 } } };
  assert.equal(channelLine(c), 'rade · RADE 10489.6400 · in sync, SNR 5.3 dB · recording 4.2 s');
  assert.equal(channelLine({ ...c, enabled: false }), 'rade · RADE 10489.6400 · off');
  assert.equal(channelLine({ ...c, state: 'error', error: 'no free narrowband channel' }), 'rade · RADE 10489.6400 · error: no free narrowband channel');
  assert.equal(channelLine({ ...c, mode: 'cw', live: { gate: 'open', level_dbfs: -80, floor_dbfs: -95.4 } }), 'rade · CW 10489.6400 · gate open, 15 dB over the floor');
});
