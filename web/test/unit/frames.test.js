import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseFrame, buildFrame, spectrumRange, requestBins, SeqTracker, KIND, FLAG, FrameError } from '../../src/api/frames.js';

test('video AU: header fields, PTS/DTS, payload view', () => {
  const payload = new Uint8Array([0, 0, 0, 1, 0x65, 1, 2, 3]);
  const m = buildFrame({ kind: KIND.VIDEO, source: 1, flags: FLAG.KEY | FLAG.DISCONTINUITY, codec: 2, seq: 0xfffffffe, pid: 256, pts: 2 ** 33 - 10, dts: 12345, pcr: 2 ** 33 - 50000, payload });
  const f = parseFrame(m.buffer);
  assert.equal(f.kind, KIND.VIDEO);
  assert.equal(f.source, 1);
  assert.equal(f.key, true);
  assert.equal(f.discontinuity, true);
  assert.equal(f.codec, 2);
  assert.equal(f.seq, 0xfffffffe);
  assert.equal(f.pid, 256);
  assert.equal(f.pts, 2 ** 33 - 10);
  assert.equal(f.dts, 12345);
  assert.equal(f.headerLength, 40);
  assert.equal(f.pcr, 2 ** 33 - 50000);
  assert.deepEqual([...f.payload], [...payload]);
});

test('PTS / DTS of -1 are null', () => {
  const f = parseFrame(buildFrame({ kind: KIND.VIDEO, pts: -1, dts: -1 }));
  assert.equal(f.pts, null);
  assert.equal(f.dts, null);
});

test('audio frame fields', () => {
  const f = parseFrame(buildFrame({ kind: KIND.AUDIO, flags: 1, codec: 19, pid: 257, pts: 900, sampleRate: 48000, channels: 2, samples: 960, payload: new Uint8Array([0xfc]) }));
  assert.equal(f.codec, 19);
  assert.equal(f.sampleRate, 48000);
  assert.equal(f.channels, 2);
  assert.equal(f.samples, 960);
  assert.equal(f.pts, 900);
  assert.equal(f.payload.length, 1);
});

test('48-byte media header: daemon receive time', () => {
  const f = parseFrame(buildFrame({ kind: KIND.AUDIO, headerLength: 48, recvUs: 91796515279, payload: new Uint8Array([1]) }));
  assert.equal(f.recvUs, 91796515279);
  assert.equal(parseFrame(buildFrame({ kind: KIND.AUDIO })).recvUs, null);
});

test('draft-1 32-byte media headers still parse (no PCR)', () => {
  const f = parseFrame(buildFrame({ kind: KIND.VIDEO, headerLength: 32, pts: 5, payload: new Uint8Array([1]) }));
  assert.equal(f.pcr, null);
  assert.deepEqual([...f.payload], [1]);
});

test('a longer header (fields appended by a later server) moves the payload', () => {
  const m = buildFrame({ kind: KIND.AUDIO, headerLength: 64, payload: new Uint8Array([7, 8]) });
  const f = parseFrame(m);
  assert.equal(f.headerLength, 64);
  assert.deepEqual([...f.payload], [7, 8]);
});

test('constellation: i16 pairs, timing-loop flag, aligned and unaligned headers', () => {
  const iq = new Int16Array([4096, -4096, -4096, 4096, 32767, -32768]);
  for (const H of [24, 25]) {
    const m = buildFrame({ kind: KIND.CONSTELLATION, flags: FLAG.TIMING_LOOP, count: 3, time: 1730730000123456, headerLength: H, payload: new Uint8Array(iq.buffer) });
    const f = parseFrame(m);
    assert.equal(f.count, 3);
    assert.equal(f.timingLoop, true);
    assert.equal(f.time, 1730730000123456);
    assert.deepEqual([...f.iq], [...iq]);
  }
});

test('constellation: count larger than the payload is clamped', () => {
  const f = parseFrame(buildFrame({ kind: KIND.CONSTELLATION, count: 1024, payload: new Uint8Array(8) }));
  assert.equal(f.count, 2);
  assert.equal(f.iq.length, 4);
});

test('spectrum f32 and u8', () => {
  const db = new Float32Array([-100, -90.5, -20]);
  const f = parseFrame(buildFrame({ kind: KIND.SPECTRUM, format: 1, centreHz: 739.75e6, binHz: 2929.6875, navg: 76, specFlags: 3, payload: new Uint8Array(db.buffer) }));
  assert.equal(f.bins, 3);
  assert.equal(f.centreHz, 739.75e6);
  assert.equal(f.binHz, 2929.6875);
  assert.equal(f.navg, 76);
  assert.equal(f.simulated, true);
  assert.equal(f.overflow, true);
  assert.equal(f.saturated, false);
  assert.deepEqual([...f.db], [...db]);

  const g = parseFrame(buildFrame({ kind: KIND.SPECTRUM, format: 2, offsetDb: -140, stepDb: 0.5, payload: new Uint8Array([0, 1, 255]) }));
  assert.deepEqual([...g.db], [-140, -139.5, -12.5]);
});

test('spectrum at N != 4096: the bin count and range come from the message (FFT core 1.1: 512..4096)', () => {
  for (const [n, fs] of [[512, 12e6], [1024, 12e6], [2048, 600e3], [4096, 600e3]]) {
    const payload = new Uint8Array(n).map((_, i) => i % 256);
    const f = parseFrame(buildFrame({ kind: KIND.SPECTRUM, source: n === 2048 ? 20 : 0, format: 2, centreHz: 744.5e6, binHz: fs / n, offsetDb: -140, stepDb: 0.5, payload }));
    assert.equal(f.bins, n);
    assert.equal(f.db.length, n);
    assert.equal(f.db[1], -139.5);
    const r = spectrumRange(f);
    assert.equal(r.spanHz, fs, `${n} bins span fs`);
    assert.equal(r.startHz, 744.5e6 - fs / 2 - fs / n / 2);
  }
  // a u8 message shorter than its bin count is refused, not drawn
  assert.throws(() => parseFrame(buildFrame({ kind: KIND.SPECTRUM, format: 2, payload: new Uint8Array(100) }).slice(0, 56 + 50)), FrameError);
  // what to ask for: the view's need, at most the source's N
  assert.equal(requestBins(2048, 4096), 2048);
  assert.equal(requestBins(2048, 1024), 1024);
  assert.equal(requestBins(4096, 2048), 2048);
  assert.equal(requestBins(1024, undefined), 1024, 'an older daemon: 4096');
  assert.equal(requestBins(1024, 512), 512);
  assert.equal(requestBins(1500, 4096), 2048, 'a power of two');
  assert.equal(requestBins(100, 4096), 512);
});

test('spectrum range: bin k centred at centre + (k - N/2) * bin', () => {
  const r = spectrumRange({ centreHz: 1000, binHz: 10, bins: 4 }, 5000);
  // bins centred at 980, 990, 1000, 1010 -> edges 975 .. 1015
  assert.equal(r.startHz, 5975);
  assert.equal(r.spanHz, 40);
});

test('malformed messages throw FrameError; unknown kinds are flagged', () => {
  assert.throws(() => parseFrame(new Uint8Array(10)), FrameError);
  const bad = buildFrame({ kind: KIND.VIDEO });
  bad[0] = 2;
  assert.throws(() => parseFrame(bad), FrameError);
  const shortH = buildFrame({ kind: KIND.VIDEO });
  new DataView(shortH.buffer).setUint16(4, 24, true);
  assert.throws(() => parseFrame(shortH), FrameError);
  const tooLong = buildFrame({ kind: KIND.VIDEO });
  new DataView(tooLong.buffer).setUint16(4, 999, true);
  assert.throws(() => parseFrame(tooLong), FrameError);
  const spec = buildFrame({ kind: KIND.SPECTRUM, format: 1, count: 100, payload: new Uint8Array(8) });
  assert.throws(() => parseFrame(spec), FrameError);
  const u = buildFrame({ kind: 9 });
  assert.equal(parseFrame(u).unknown, true);
});

test('sequence tracker: gaps per stream, u32 wrap, restarts', () => {
  const t = new SeqTracker();
  const f = (kind, source, seq) => ({ kind, source, seq });
  assert.equal(t.check(f(1, 0, 10)), 0);
  assert.equal(t.check(f(1, 0, 11)), 0);
  assert.equal(t.check(f(2, 0, 500)), 0);   // other stream
  assert.equal(t.check(f(1, 0, 15)), 3);
  assert.equal(t.check(f(1, 1, 1)), 0);    // other slot
  assert.equal(t.check(f(1, 0, 0xffffffff)), 0);  // backwards: not a gap
  assert.equal(t.check(f(1, 0, 0)), 0);    // wrap
  assert.equal(t.check(f(1, 0, 2)), 1);
});
