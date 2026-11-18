import { test } from 'node:test';
import assert from 'node:assert/strict';
import { scanText } from '../../src/freq.js';

const base = { index: 1, count: 2, pass: 1, modcod: 'qpsk2/3', pilots: true, dwell_s: 0.357, elapsed_s: 0.21, pls: true, detected: false, unsupported: null };

test('scanText: PLS header search, hint, sweep, no PLS decoder', () => {
  assert.equal(scanText(null), '');
  const h = { ...base, mode: 'headers', quiet_passes: 0, sweep_after: 3, last_decode: null };
  assert.equal(scanText(h), 'Searching PLS headers (pilots on/off): pilots on · 0.2 / 0.4 s');
  assert.ok(!scanText(h).includes('/2'), 'no hypothesis count in the header search');
  assert.equal(scanText({ ...h, quiet_passes: 2 }), 'Searching PLS headers (pilots on/off): pilots on · 0.2 / 0.4 s · no header 2/3');
  const ld = { modcod: 'qpsk3/4', pilots: true, short: false, supported: true, confident: true, run: 3, age_s: 0.12 };
  assert.equal(scanText({ ...h, detected: true, modcod: 'qpsk3/4', last_decode: ld }),
    'PLS hint: trying QPSK 3/4, pilots on · 0.2 / 0.4 s · last PLS: QPSK 3/4, pilots on ×3, 0.1 s ago');
  const d8 = { ...ld, modcod: '8psk2/3', supported: false, run: 7 };
  assert.match(scanText({ ...h, last_decode: d8 }), /last PLS: 8PSK 2\/3, pilots on ×7 \(not supported\)/);
  const sw = { ...base, mode: 'sweep', index: 4, count: 22, pass: 4, modcod: 'qpsk1/2', pilots: false, quiet_passes: 0, sweep_after: 3, last_decode: null };
  assert.equal(scanText(sw), 'No usable PLS header: sweeping MODCODs, QPSK 1/2, pilots off (5/22, pass 4) · 0.2 / 0.4 s');
  assert.equal(scanText({ ...sw, pls: false, sweep_after: 0 }), 'Trying QPSK 1/2, pilots off (5/22, pass 4) · 0.2 / 0.4 s');
  // protocol <= 1.8 daemons send no mode: the sweep text
  const old = { ...base, index: 2, count: 22, pls: false };
  assert.equal(scanText(old), 'Trying QPSK 2/3, pilots on (3/22, pass 1) · 0.2 / 0.4 s');
  assert.equal(scanText({ ...old, pls: true, unsupported: '8psk2/3' }), 'Trying QPSK 2/3, pilots on (3/22, pass 1) · 0.2 / 0.4 s · PLS: 8psk2/3 (not supported)');
});

test('8PSK and short FECFRAMEs (protocol 1.14): labels, scan text, QEF thresholds', async () => {
  const { codeLabel, hasShort, qefModcod, SHORT_QEF_DB } = await import('../../src/freq.js');
  const dvbs2 = await import('hamui/src/js/ham/dvbs2.js');
  assert.equal(codeLabel('8psk2/3', false), '8PSK 2/3');
  assert.equal(codeLabel('qpsk1/4', true), 'QPSK 1/4 short');
  assert.equal(codeLabel('auto', true), 'auto');
  assert.ok(hasShort('8psk8/9') && hasShort('qpsk1/4') && !hasShort('qpsk9/10') && !hasShort('8psk9/10') && !hasShort('auto'));
  const h = { ...base, mode: 'headers', detected: true, modcod: '8psk2/3', short: true, quiet_passes: 0, sweep_after: 3,
    last_decode: { modcod: '8psk2/3', pilots: true, short: true, supported: true, confident: true, run: 2, age_s: 0.1 } };
  assert.equal(scanText(h), 'PLS hint: trying 8PSK 2/3 short, pilots on · 0.2 / 0.4 s · last PLS: 8PSK 2/3 short, pilots on ×2, 0.1 s ago');
  // EN 302 307 Table 13 (normal frames), + 0.2..0.3 dB for short frames (clause 6)
  assert.equal(qefModcod(dvbs2.getModcod, '8psk3/5', false).esn0, 5.5);
  assert.equal(qefModcod(dvbs2.getModcod, '8psk9/10', false).esn0, 10.98);
  const s = qefModcod(dvbs2.getModcod, '8psk2/3', true);
  assert.equal(s.name, '8PSK 2/3 short');
  assert.ok(Math.abs(s.esn0 - (6.62 + SHORT_QEF_DB)) < 1e-9 && SHORT_QEF_DB >= 0.2 && SHORT_QEF_DB <= 0.3);
  assert.equal(qefModcod(dvbs2.getModcod, 'qpsk1/4', true).esn0, -2.35 + SHORT_QEF_DB);
  assert.equal(qefModcod(dvbs2.getModcod, null, false), null);
});
