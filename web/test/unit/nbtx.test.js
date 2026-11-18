// Narrowband transmit: the FT8 / FT4 QSO helper, the frequency and mode
// helpers, the microphone resampler and the uplink message (kind 18).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { formatReport, messages, parse, slotParity, Qso, isCall, isGrid } from '../../src/nbtx/ft8qso.js';
import { extent, inBand, uplinkForIf, modePatch, panelMode, armSummaryRows } from '../../src/nbtx/plan.js';
import { Resampler, micMessage, floatToS16 } from '../../src/nbtx/mic.js';
import { parseUpHeader } from '../../src/tx/uplink.js';

test('reports and messages', () => {
  assert.equal(formatReport(-7), '-07');
  assert.equal(formatReport(3.4), '+03');
  assert.equal(formatReport(-40), '-30');
  const m = messages({ myCall: 'm0abc', myGrid: 'io91wm', dxCall: 'dl1abc', report: -12 });
  assert.deepEqual(m, { 1: 'DL1ABC M0ABC IO91', 2: 'DL1ABC M0ABC -12', 3: 'DL1ABC M0ABC R-12', 4: 'DL1ABC M0ABC RR73', 5: 'DL1ABC M0ABC 73', 6: 'CQ M0ABC IO91' });
  assert.equal(messages({ myCall: 'M0ABC' })[1], null);
  assert.ok(isCall('DL1ABC') && !isCall('CQ') && isGrid('JO62') && !isGrid('RR73'));
});

test('parse', () => {
  assert.deepEqual(parse('CQ DL1ABC JO62'), { to: 'CQ', de: 'DL1ABC', kind: 'cq', grid: 'JO62', report: null });
  assert.equal(parse('CQ DX DL1ABC JO62').de, 'DL1ABC');
  assert.equal(parse('M0ABC DL1ABC -05').kind, 'report');
  assert.equal(parse('M0ABC DL1ABC R+02').report, 2);
  assert.equal(parse('M0ABC DL1ABC RR73').kind, 'rr73');
  assert.equal(parse('M0ABC DL1ABC JO62').kind, 'grid');
  assert.equal(parse('M0ABC DL1ABC 73').kind, '73');
});

test('slot parity', () => {
  assert.equal(slotParity(1_800_000_000), 'even');     // :00 (1_800_000_000 / 15 even)
  assert.equal(slotParity(1_800_000_015), 'odd');
  assert.equal(slotParity(1_800_000_007.5, 7.5), 'odd');
});

test('a QSO: answer a CQ, auto-sequence to 73', () => {
  const q = new Qso({ myCall: 'M0ABC', myGrid: 'IO91' });
  // a CQ in an even slot: answer in the odd ones
  let r = q.pick({ message: 'CQ DL1ABC JO62', slot: 1_800_000_000, snr: -8 });
  assert.deepEqual(r, { tx: 1, parity: 'odd' });
  assert.equal(q.text(), 'DL1ABC M0ABC IO91');
  // others are ignored
  assert.equal(q.onDecode({ message: 'M0ABC G4XYZ -10', slot: 1_800_000_030, snr: -3 }), null);
  r = q.onDecode({ message: 'M0ABC DL1ABC -11', slot: 1_800_000_030, snr: -9 });
  assert.equal(r.tx, 3);
  assert.equal(q.text(), 'DL1ABC M0ABC R-09', 'the report follows their latest SNR');
  r = q.onDecode({ message: 'M0ABC DL1ABC RR73', slot: 1_800_000_060, snr: -9 });
  assert.equal(r.tx, 5);
  assert.deepEqual(q.sent(5), { tx: 0, parity: 'odd' });
  assert.ok(q.done);
});

test('a QSO: my CQ answered', () => {
  const q = new Qso({ myCall: 'M0ABC', myGrid: 'IO91' });
  let r = q.onDecode({ message: 'M0ABC DL1ABC JO62', slot: 1_800_000_015, snr: -14 });
  assert.deepEqual(r, { tx: 2, parity: 'even' });
  assert.equal(q.text(), 'DL1ABC M0ABC -14');
  r = q.onDecode({ message: 'M0ABC DL1ABC R-10', slot: 1_800_000_045, snr: -12 });
  assert.equal(r.tx, 4);
  r = q.onDecode({ message: 'M0ABC DL1ABC 73', slot: 1_800_000_075 });
  assert.equal(r.tx, 0, 'done after their 73');
  q.reset();
  assert.equal(q.text(), 'CQ M0ABC IO91');
});

test('frequencies, extent, band', () => {
  assert.equal(uplinkForIf(739.75e6, 9750e6), 2400.25e6);
  const c = { mode: 'usb', freq_hz: 2400.25e6, ssb_low_hz: 300, ssb_high_hz: 2700, ft8_audio_hz: 1500, tone_hz: 1000, two_tone_hz: [700, 1900] };
  assert.deepEqual(extent(c), [300, 2700]);
  assert.deepEqual(extent({ ...c, mode: 'lsb' }), [-2700, -300]);
  assert.deepEqual(extent({ ...c, mode: 'ft8' }), [1500, 1550]);
  const lim = { band_min_hz: 2400e6, band_max_hz: 2400.5e6 };
  assert.ok(inBand(c, lim));
  assert.ok(!inBand({ ...c, freq_hz: 2400.4985e6 }, lim));
  assert.ok(inBand({ ...c, freq_hz: 2400.4985e6, mode: 'lsb' }, lim));
});

test('RADE is USB with a linear path and a long buffer', () => {
  assert.deepEqual(modePatch('rade'), { mode: 'usb', compress_db: 0, mic_gain_db: 0, mic_buffer_ms: 200, ssb_low_hz: 300, ssb_high_hz: 2700 });
  assert.deepEqual(modePatch('usb', { mic_buffer_ms: 200 }), { mode: 'usb', mic_buffer_ms: 80 });
  assert.deepEqual(modePatch('cw', { mic_buffer_ms: 200 }), { mode: 'cw' });
  assert.equal(panelMode('usb', true), 'rade');
  assert.equal(panelMode('lsb', true), 'lsb');
  const rows = armSummaryRows({ mode: 'usb', freq_hz: 2400.25e6, rf_low_hz: 2400.2503e6, rf_high_hz: 2400.2527e6, downlink_hz: 10489.75e6, band_min_hz: 2400e6, band_max_hz: 2400.5e6,
    tx_lo_hz: 2401.25e6, offset_hz: -1e6, atten_db: 40, level_db: -1, timeout_s: 600, heartbeat_s: 3 }, { rade: true });
  assert.match(rows[0][1], /RADE/);
  assert.ok(!rows.some((r) => r[2] === 'tx'));
});

test('resampler: 48 kHz -> 12 kHz blocks, a tone keeps its frequency and level', () => {
  const rs = new Resampler(48000);
  const blocks = [];
  const n = 48000;
  const x = new Float32Array(n);
  for (let i = 0; i < n; i++) x[i] = 0.5 * Math.sin((2 * Math.PI * 700 * i) / 48000);
  // in odd-sized pieces, as AudioWorklet quanta of other sizes would come
  for (let i = 0; i < n; i += 128) rs.push(x.subarray(i, i + 128), (b) => blocks.push(b));
  assert.equal(blocks.length, 50);
  assert.ok(blocks.every((b) => b.length === 240));
  const y = Float64Array.from(blocks.slice(10).flatMap((b) => Array.from(b)), (v) => v / 32767);
  const dft = (f) => { let re = 0, im = 0; for (let k = 0; k < y.length; k++) { re += y[k] * Math.cos((2 * Math.PI * f * k) / 12000); im += y[k] * Math.sin((2 * Math.PI * f * k) / 12000); } return (2 * Math.hypot(re, im)) / y.length; };
  assert.ok(Math.abs(dft(700) - 0.5) < 0.01, `amplitude ${dft(700)}`);
  assert.ok(dft(1400) < 0.005);
  assert.ok(Math.abs(rs.takePeak() - 0.5) < 1e-3);
  // 44.1 kHz too (the browser's rate on some systems)
  const r2 = new Resampler(44100);
  let out = 0;
  r2.push(new Float32Array(44100), (b) => { out += b.length; });
  assert.ok(Math.abs(out - 12000) <= 240);
  // an alias above 6 kHz is filtered
  const r3 = new Resampler(48000);
  const z = [];
  const hi = new Float32Array(48000).map((_, i) => 0.5 * Math.sin((2 * Math.PI * 9000 * i) / 48000));
  r3.push(hi, (b) => z.push(...b));
  const rms = Math.sqrt(z.slice(2400).reduce((a, v) => a + (v / 32767) ** 2, 0) / (z.length - 2400));
  assert.ok(rms < 0.01, `9 kHz leaks ${rms}`);
});

test('microphone uplink message (kind 18)', () => {
  const m = micMessage(7, 1234567, Int16Array.from([1, -2, 3]));
  const h = parseUpHeader(m);
  assert.equal(h.kind, 18);
  assert.equal(h.headerLength, 32);
  assert.equal(h.codecId, 1);
  assert.equal(h.seq, 7);
  assert.equal(h.timestampUs, 1234567);
  assert.equal(h.durationUs, 250);
  assert.deepEqual(Array.from(new Int16Array(h.payload.slice().buffer)), [1, -2, 3]);
  // float (RADE modem audio) is converted
  assert.deepEqual(Array.from(floatToS16(Float32Array.from([0.5, -2]))), [16384, -32767]);
  assert.equal(parseUpHeader(micMessage(0, 0, Float32Array.from([0.5]))).payload.length, 2);
});
