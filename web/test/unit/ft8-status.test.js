import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ft8Status, ft8OffText, listSubtitle, showsDaemon } from '../../src/nb/ft8-status.js';

test('FT8 card: says whether the browser or the station decoder is shown', () => {
  const base = { ft8Mode: 'off', ft8State: 'off', ft8Stats: {}, lnbLo: 9750e6, ft8Daemon: null };
  assert.equal(ft8Status(base), 'off');
  assert.match(ft8OffText(base), /^Decoding is off\. Decode your receiver's sound, decoded in this browser/);
  const daemon = { ...base, ft8Daemon: { enabled: true, state: 'running', mode: 'FT8', freq_hz: 739544000, downlink_hz: 10489544000, decodes: 37 } };
  assert.equal(showsDaemon(daemon), true);
  assert.equal(ft8Status(daemon), 'station decoder · FT8 10489.5440 · 37 decodes');
  assert.match(ft8OffText(daemon), /^Showing the station's background decoder \(FT8 at 10489\.5440 USB\).*This browser's decoder is off/);
  assert.doesNotMatch(ft8OffText(daemon), /Decoding is off/);
  assert.equal(listSubtitle(daemon, 'own'), '10489.5440 USB · station decoder');
  const waiting = { ...daemon, ft8Daemon: { ...daemon.ft8Daemon, state: 'waiting', downlink_hz: undefined } };
  assert.equal(showsDaemon(waiting), false);
  assert.match(ft8OffText(waiting), /is waiting for a USB receiver at 10489\.5440/);
  assert.equal(ft8Status(waiting), 'station decoder · FT8 10489.5440 · waiting');
  assert.equal(listSubtitle(waiting, 'own'), 'own');
  // this browser's decoder on: its own status, the daemon's ignored
  const own = { ...daemon, ft8Mode: 'FT8', ft8State: 'running', ft8Stats: { decodes: 3, slots: 2 } };
  assert.equal(showsDaemon(own), false);
  assert.equal(ft8Status(own), 'FT8 · in this browser · 3 decodes in 2 slots');
  assert.equal(ft8Status({ ...base, ft8Daemon: { enabled: false, state: 'off' } }), 'off');
});
