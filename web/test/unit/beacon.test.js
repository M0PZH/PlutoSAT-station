import { test } from 'node:test';
import assert from 'node:assert/strict';
import { beaconBadge } from '../../src/ui/beacon.js';

test('beacon badge: hidden while off, the correction while locked, the state otherwise', () => {
  assert.equal(beaconBadge(null), null);
  assert.equal(beaconBadge({ enabled: false, state: 'off' }), null);
  const b = beaconBadge({ enabled: true, state: 'locked', correction_hz: 12.345, snr_db: 34, drift_hz_s: 0.2, beacon: 'centre' });
  assert.equal(b.text, 'Beacon lock +12.3 Hz');
  assert.equal(b.tone, 'rx');
  assert.match(b.title, /PSK · correction \+12\.3 Hz · SNR 34 dB · drift 0\.20 Hz\/s/);
  assert.equal(beaconBadge({ enabled: true, state: 'holding', correction_hz: -3 }).text, 'Beacon holding −3.0 Hz');
  assert.equal(beaconBadge({ enabled: true, state: 'searching', correction_hz: 0 }).tone, 'warn');
  const w = beaconBadge({ enabled: true, state: 'waiting', error: 'no free narrowband channel' });
  assert.equal(w.text, 'Beacon waiting');
  assert.match(w.title, /no free narrowband channel/);
});
