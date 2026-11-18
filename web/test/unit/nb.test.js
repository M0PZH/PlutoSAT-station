import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  sMeter, DEFAULT_S_CAL_DB, dialForClick, dialForModeChange, audioPitchOf, rfPassband, audioPassband, ssbEdges, clampDial, fineStep,
} from '../../src/nb/tuning.js';
import { NbTimeline } from '../../src/nb/timeline.js';
import { resolve } from 'node:path';
import { parseFrame, buildFrame, KIND, spectrumStream } from '../../src/api/frames.js';
import { Subscriptions } from '../../src/api/socket.js';

// HamUI's channel plans (the pinned source; vite aliases 'hamui' to it)
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const { bandplans, regionAt } = await import(resolve(hamui, 'src/js/ham/channels.js'));
const { AudioRing } = await import(resolve(hamui, 'src/js/media/audio-core.js'));

const IF = (mhz) => Math.round(mhz * 1e6 - 9750e6);

test('S-meter: dBFS + calibration -> dBm -> S units (S9 = -73 dBm, 6 dB per unit)', () => {
  assert.equal(DEFAULT_S_CAL_DB, -24);
  // the simulated band noise in USB 2.7 kHz (-93.5 dBFS) reads S1-S2 with the default
  const noise = sMeter(-93.5);
  assert.ok(noise.s >= 1 && noise.s <= 2, noise.label);
  assert.equal(noise.dbm, -117.5);
  assert.equal(sMeter(-49).label, 'S9');                  // -73 dBm
  assert.equal(sMeter(-49 - 6).label, 'S8');
  assert.equal(sMeter(-49 - 54).label, 'S0');             // S0 = -127 dBm
  assert.equal(sMeter(-49 - 80).label, 'S0');             // clamped
  assert.equal(sMeter(-49 + 20).label, 'S9+20');
  assert.equal(sMeter(-49 + 14).over, 10);                // rounded to 10 dB
  // the calibration shifts everything
  assert.equal(sMeter(-93.5, -30).dbm, -123.5);
  assert.equal(sMeter(-73, 0).label, 'S9');
  assert.equal(sMeter(NaN).label, 'S0');
});

test('passbands mirror the daemon (ssb_edges, rf_band)', () => {
  assert.deepEqual(ssbEdges(2400), [300, 2700]);
  assert.deepEqual(ssbEdges(2700), [200, 2900]);
  assert.deepEqual(ssbEdges(3000), [150, 3150]);
  assert.deepEqual(rfPassband('usb', 2700), [200, 2900]);
  assert.deepEqual(rfPassband('lsb', 2700), [-2900, -200]);
  assert.deepEqual(rfPassband('cw', 500), [-250, 250]);
  assert.deepEqual(audioPassband('cw', 500, 700), [450, 950]);
});

test('click-to-tune: the clicked signal lands at the pitch (USB / LSB / CW)', () => {
  const sig = IF(10489.525);
  // USB: dial 1 kHz below the signal, heard at +1000 Hz
  const usb = dialForClick(sig, 'usb');
  assert.equal(usb, sig - 1000);
  assert.equal(audioPitchOf(sig, usb, 'usb'), 1000);
  // LSB: dial 1 kHz above, heard at 1000 Hz
  const lsb = dialForClick(sig, 'lsb');
  assert.equal(lsb, sig + 1000);
  assert.equal(audioPitchOf(sig, lsb, 'lsb'), 1000);
  // CW: the dial is the carrier; it sounds at the CW pitch
  const cw = dialForClick(sig, 'cw');
  assert.equal(cw, sig);
  assert.equal(audioPitchOf(sig, cw, 'cw', 650), 650);
  // the signal is inside the receive passband in every mode
  for (const [mode, dial, filter] of [['usb', usb, 2700], ['lsb', lsb, 2700], ['cw', cw, 500]]) {
    const [lo, hi] = rfPassband(mode, filter);
    assert.ok(sig >= dial + lo && sig <= dial + hi, mode);
  }
  // custom pitch, rounding to the step
  assert.equal(dialForClick(1_000_123, 'usb', { ssbPitch: 1500, step: 10 }), 998_620);
  assert.equal(dialForClick(1_000_123, 'cw', { step: 1 }), 1_000_123);
});

test('mode changes keep the carrier at the pitch', () => {
  const f = IF(10489.700);
  // a carrier heard at 700 Hz in USB is at dial + 700: CW tunes the dial there
  const cw = dialForModeChange(f, 'usb', 'cw', 700);
  assert.equal(cw, f + 700);
  assert.equal(audioPitchOf(f + 700, cw, 'cw', 700), 700);
  // and back: USB hears it at 700 Hz again
  assert.equal(dialForModeChange(cw, 'cw', 'usb', 700), f);
  // LSB <-> CW: the carrier below the dial
  const cwl = dialForModeChange(f, 'lsb', 'cw', 700);
  assert.equal(cwl, f - 700);
  assert.equal(dialForModeChange(cwl, 'cw', 'lsb', 700), f);
  // USB <-> LSB keeps the dial
  assert.equal(dialForModeChange(f, 'usb', 'lsb'), f);
  assert.equal(dialForModeChange(f, 'usb', 'usb'), f);
});

test('VFO limits and fine steps', () => {
  const cfg = { vfo_min_hz: 739.45e6, vfo_max_hz: 740.05e6 };
  assert.equal(clampDial(739e6, cfg), 739.45e6);
  assert.equal(clampDial(741e6, cfg), 740.05e6);
  assert.equal(clampDial(739.7e6, cfg), 739.7e6);
  assert.equal(clampDial(5, null), 5);
  assert.equal(fineStep('cw'), 10);
  assert.equal(fineStep('usb'), 50);
  assert.equal(fineStep('usb', true), 500);
});

test('NB audio timeline: continuous blocks play on, a new session or a counter going back restarts', () => {
  const t = new NbTimeline();
  assert.equal(t.block({ counter: 0, samples: 360, gap: true, session: 1 }).action, 'restart');   // the first block
  assert.equal(t.block({ counter: 360, samples: 360, session: 1 }).action, 'push');
  // gaps (flag and / or a counter skipping ahead) are the player's job (fillGaps): push at the counter
  assert.equal(t.block({ counter: 1800, samples: 360, gap: true, session: 1 }).action, 'push');
  assert.equal(t.block({ counter: 2880, samples: 360, session: 1 }).action, 'push');
  assert.equal(t.block({ counter: 3240 + 60000, samples: 360, gap: true, session: 1 }).action, 'push');
  // a new session (counter from 0), a counter going backwards
  assert.equal(t.block({ counter: 0, samples: 360, gap: true, session: 2 }).action, 'restart');
  assert.equal(t.block({ counter: 360, samples: 360, session: 2 }).action, 'push');
  assert.equal(t.block({ counter: 0, samples: 360, session: 2 }).action, 'restart');
  assert.equal(t.stats.restarts, 3);
  assert.equal(t.stats.flagged, 4);
  t.reset();
  assert.equal(t.block({ counter: 1080, samples: 360, session: 2 }).action, 'restart');
});

test('NB audio gaps: HamUI\'s AudioRing plays a skipped counter stretch as silence, up to maxGap', () => {
  // the ring as NbAudio configures the player: 12 kHz in, gaps filled up to 250 ms
  const ring = new AudioRing({ inRate: 12000, outRate: 48000, target: 0.08, fillGaps: true, maxGap: 0.25 });
  const blk = () => [new Float32Array(360).fill(0.5)];
  const at = (counter) => (counter / 12000) * 90000;      // the stream time NbAudio passes (time = counter / 12000)
  ring.push(blk(), at(0));
  ring.push(blk(), at(360));
  ring.push(blk(), at(1800));                              // 1080 samples (90 ms) missing
  assert.equal(ring.stats.gaps, 1);
  assert.ok(Math.abs(ring.stats.gapSeconds - 0.09) < 1e-9);
  assert.equal(ring.frames, 3 * 360 + 1080);              // 3 blocks + the silence
  ring.push(blk(), at(2160 + 6000));                       // 500 ms missing: more than maxGap, plays on
  assert.equal(ring.stats.gaps, 1);
});

test('binary kinds 5 (NB audio) and 6 (NB meter) and the 1.1 media epoch', () => {
  const pcm = new Int16Array([1, -2, 32767, -32768]);
  const a = parseFrame(buildFrame({ kind: KIND.NB_AUDIO, source: 2, flags: 3, seq: 9, counter: 123456, session: 7, recvUs: 42, payload: pcm }));
  assert.equal(a.kind, 5);
  assert.equal(a.channel, 2);
  assert.equal(a.nbGap, true);
  assert.equal(a.counter, 123456);
  assert.equal(a.samples, 4);
  assert.equal(a.sampleRate, 12000);
  assert.equal(a.session, 7);
  assert.equal(a.recvUs, 42);
  assert.deepEqual([...a.pcm], [1, -2, 32767, -32768]);
  const m = parseFrame(buildFrame({ kind: KIND.NB_METER, source: 1, session: 7, counter: 1200, levelDb: -93.5, peakDb: -88, channelDb: -70.25, agcDb: 55 }));
  assert.equal(m.kind, 6);
  assert.equal(m.session, 7);
  assert.equal(m.levelDb, -93.5);
  assert.equal(m.channelDb, -70.25);
  assert.equal(m.agcDb, 55);
  // video with the 56-byte header carries the timeline epoch; 48 bytes (1.0) does not
  const v = parseFrame(buildFrame({ kind: KIND.VIDEO, pts: 9000, epoch: 4, payload: new Uint8Array([0, 0, 1]) }));
  assert.equal(v.headerLength, 56);
  assert.equal(v.epoch, 4);
  assert.deepEqual([...v.payload], [0, 0, 1]);
  const v10 = parseFrame(buildFrame({ kind: KIND.VIDEO, pts: 9000, headerLength: 48, recvUs: 5 }));
  assert.equal(v10.epoch, null);
  // spectrum sources: wideband, NB zooms, NB overview
  assert.equal(spectrumStream(0), 'spectrum');
  assert.equal(spectrumStream(17), 'nb.zoom');
  assert.equal(spectrumStream(20), 'nb.spectrum');
  assert.equal(spectrumStream(23), 'nb.zoom', 'channels 5..7 (nbiq 2.1)');
  assert.equal(spectrumStream(24), 'spectrum');
});

test('subscriptions: spectrum options per stream, one subscribe each', () => {
  const s = new Subscriptions();
  s.add(['spectrum'], { spectrum: { bins: 1024, format: 'u8' } });
  s.add(['nb.spectrum'], { 'nb.spectrum': { bins: 4096, format: 'u8' } });
  s.add(['radio']);
  assert.deepEqual(s.diff(), [
    { type: 'subscribe', streams: ['radio'] },
    { type: 'subscribe', streams: ['nb.spectrum'], spectrum: { bins: 4096, format: 'u8' } },
    { type: 'subscribe', streams: ['spectrum'], spectrum: { bins: 1024, format: 'u8' } },
  ]);
  s.add([], { 'nb.spectrum': { bins: 2048, format: 'u8' } });
  assert.deepEqual(s.diff(), [{ type: 'subscribe', streams: ['nb.spectrum'], spectrum: { bins: 2048, format: 'u8' } }]);
  assert.deepEqual(s.diff(), []);
});

test('NB band plan: HamUI\'s AMSAT-DL plan, regions with the mode a click suggests', () => {
  const p = bandplans.qo100Narrowband;
  assert.equal(p, bandplans.qo100Narrowband2020);
  assert.equal(p.regions[0].from, 10489.5e6);
  assert.equal(p.regions.at(-1).to, 10490e6);
  for (let i = 1; i < p.regions.length; i++) assert.equal(p.regions[i].from, p.regions[i - 1].to);
  assert.equal(regionAt(p, 10489.525e6).label, 'CW');
  assert.equal(regionAt(p, 10489.525e6).data.mode, 'cw');
  assert.equal(regionAt(p, 10489.700e6).label, 'SSB');
  assert.equal(regionAt(p, 10489.860e6).label, 'Emerg');
  assert.equal(regionAt(p, 10490.1e6), null);
  assert.equal(p.select, 'rx');
  assert.ok(p.fixed.some((f) => f.hz === 10489.750e6 && f.rxOnly && f.data.mode === 'usb'));
});
