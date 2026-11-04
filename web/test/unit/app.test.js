import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Backoff, Subscriptions } from '../../src/api/socket.js';
import { ServerClock } from '../../src/api/rest.js';
import { checkSymRate, SYM_RATE_PRESETS, symRateLabel, offsetFor, downlinkOfSlot, modcodLabel, inSpan, formatOffset } from '../../src/freq.js';

test('backoff doubles up to the cap and resets', () => {
  const b = new Backoff({ base: 0.5, max: 8, jitter: 0, random: () => 0.5 });
  assert.deepEqual([1, 2, 3, 4, 5, 6, 7].map(() => b.next()), [0.5, 1, 2, 4, 8, 8, 8]);
  b.reset();
  assert.equal(b.next(), 0.5);
  const j = new Backoff({ base: 1, jitter: 0.25, random: () => 0 });
  assert.equal(j.next(), 0.75);
});

test('subscriptions: reference counts, diffs, unavailable streams, resubscribe after reconnect', () => {
  const s = new Subscriptions();
  const a = s.add(['rx0.status', 'rx0.video']);
  const b = s.add(['rx0.status', 'rx1.status']);
  const avail = ['rx0.status', 'rx0.video', 'spectrum'];
  assert.deepEqual(s.diff(avail), [{ type: 'subscribe', streams: ['rx0.status', 'rx0.video'] }]);
  assert.deepEqual(s.diff(avail), []);
  a();
  a();                                   // releasing twice is harmless
  assert.deepEqual(s.diff(avail), [{ type: 'unsubscribe', streams: ['rx0.video'] }]);
  s.lost();
  assert.deepEqual(s.diff(avail), [{ type: 'subscribe', streams: ['rx0.status'] }]);
  b();
  assert.deepEqual(s.diff(avail), [{ type: 'unsubscribe', streams: ['rx0.status'] }]);
});

test('subscriptions: spectrum options are sent with the subscribe and re-sent when they change', () => {
  const s = new Subscriptions();
  s.add(['spectrum'], { spectrum: { bins: 1024, format: 'u8' } });
  assert.deepEqual(s.diff(), [{ type: 'subscribe', streams: ['spectrum'], spectrum: { bins: 1024, format: 'u8' } }]);
  s.add([], { spectrum: { bins: 2048, format: 'u8' } });
  assert.deepEqual(s.diff(), [{ type: 'subscribe', streams: ['spectrum'], spectrum: { bins: 2048, format: 'u8' } }]);
});

test('server clock keeps the sample with the shortest round trip', () => {
  const c = new ServerClock();
  c.sample(10.0, 10.2, 5_000_000);           // offset 5 - 10.1 = -5.1, rtt 0.2
  c.sample(11.0, 11.01, 6_000_000 - 50_000); // better: offset 5.95 - 11.005 = -5.055
  assert.ok(Math.abs(c.toLocal(6_000_000) - 11.055) < 1e-9);
  c.sample(12.0, 12.5, 0);                    // worse: ignored
  assert.ok(Math.abs(c.toLocal(6_000_000) - 11.055) < 1e-9);
});

test('symbol rates: 6 MS/s divided by an integer decimation (1..1024), 0.5 % tolerance, limits', () => {
  const info = { adc_rate_hz: 12e6, sym_rate: { min: 5859.375, max: 2.4e6 } };
  assert.equal(checkSymRate(333e3, info).ok, true);         // 333.33 k within 0.5 %
  assert.equal(checkSymRate(333e3, info).decimation, 18);
  assert.equal(checkSymRate(2e6, info).ok, true);
  assert.equal(checkSymRate(1.5e6, info).ok, true);
  assert.equal(checkSymRate(250e3, info).ok, true);
  // every standard QO-100 rate (integer kS) runs: 33000 -> d 182 (32.967 k), 66000 -> d 91 (65.934 k)
  for (const sr of SYM_RATE_PRESETS) assert.equal(checkSymRate(sr, info).ok, true, String(sr));
  assert.equal(checkSymRate(33000, info).decimation, 182);
  assert.equal(checkSymRate(66000, info).decimation, 91);
  assert.equal(symRateLabel(333000), '333 kS');
  assert.equal(symRateLabel(1500000), '1.5 MS');
  assert.equal(checkSymRate(5000, info).ok, false);
  assert.match(checkSymRate(5000, info).reason, /below/);
  const odd = checkSymRate(400e3, info);                    // 6e6/400e3 = 15 -> fine
  assert.equal(odd.ok, true);
  const bad = checkSymRate(420e3, info);                    // 14.29
  assert.equal(bad.ok, false);
  assert.equal(Math.round(bad.nearest), 428571);
});

test('frequency mapping: downlink <-> slot offset', () => {
  assert.equal(offsetFor(10491.5e6, 739.75e6, 9750e6), 1.75e6);
  assert.equal(downlinkOfSlot(1.75e6, 739.75e6, 9750e6), 10491.5e6);
  assert.equal(inSpan(10494.75e6, 0.5e6, 739.75e6, 9750e6), true);
  assert.equal(inSpan(10499e6, 0.5e6, 739.75e6, 9750e6), false);
  assert.equal(modcodLabel('qpsk2/3'), 'QPSK 2/3');
  assert.equal(modcodLabel('qpsk9/10'), 'QPSK 9/10');
  assert.equal(formatOffset(-1834.2), '−1.83 kHz');
});
