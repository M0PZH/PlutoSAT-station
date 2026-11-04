import { test } from 'node:test';
import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { EpochTracker } from '../../src/media/epoch.js';

// The epoch adapter in front of HamUI's SyncCore (the pinned source, as the player uses it).
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const { SyncCore } = await import(resolve(hamui, 'src/js/media/index.js'));

const PTS = 90000;
const vid = (t, o = {}) => ({ pts: Math.round(t * PTS), dts: null, key: false, discontinuity: false, ...o });
const aud = (t, o = {}) => ({ pts: Math.round(t * PTS), discontinuity: false, ...o });
const AUD_DUR = 0.02 * PTS;

function setup() {
  const core = new SyncCore(), ep = new EpochTracker();
  const v = (f) => { const a = ep.adapt(f, 'video', core); return { ...core.video(a.frame), resetDecoder: a.resetDecoder, epoch: a.epoch }; };
  const a = (f) => { const x = ep.adapt(f, 'audio', core); return core.audio(x.frame, AUD_DUR); };
  return { core, ep, v, a };
}

test('epoch: the first key frame starts the timeline', () => {
  const { v, a } = setup();
  assert.equal(a(aud(0.0, { epoch: 1, discontinuity: true })).action, 'hold');
  const r = v(vid(0.0, { key: true, discontinuity: true, epoch: 1 }));
  assert.equal(r.action, 'decode');
  assert.equal(r.timeline, true);
  assert.equal(r.epoch, 'drop');      // the audio saw the epoch first; the waiting core starts the timeline anyway
});

test('epoch: a queue drop (flag, same epoch) keeps the timeline and the audio; video resyncs at the key frame', () => {
  const { core, ep, v, a } = setup();
  v(vid(0, { key: true, discontinuity: true, epoch: 3 }));
  for (let i = 1; i < 25; i++) { v(vid(i * 0.04, { epoch: 3 })); a(aud(i * 0.02, { epoch: 3 })); }
  const timelines = core.stats.timelines;
  // the server dropped 2 s of video (whole GOPs): the next video is a key frame with the flag, PTS 2 s later
  const r = v(vid(3.0, { key: true, discontinuity: true, epoch: 3 }));
  assert.equal(r.action, 'decode');
  assert.equal(r.timeline, false, 'no new timeline: audio keeps playing');
  assert.equal(r.resetDecoder, true, 'the decoder restarts at this key frame');
  assert.equal(core.stats.timelines, timelines);
  // audio continues where it was (no audio was dropped)
  assert.equal(a(aud(0.5, { epoch: 3 })).action, 'decode');
  // an audio drop (flag, same epoch, PTS 1.5 s on) is only a gap, not a new timeline
  const g = a(aud(2.0, { epoch: 3, discontinuity: true }));
  assert.equal(g.action, 'decode');
  assert.equal(g.timeline, false);
  assert.equal(core.waiting, false);
  assert.equal(ep.stats.videoDrops, 1);
  assert.equal(ep.stats.audioDrops, 1);
});

test('epoch: a new epoch resets both (audio waits for the key frame of the new timeline)', () => {
  const { core, v, a } = setup();
  v(vid(10, { key: true, discontinuity: true, epoch: 3 }));
  a(aud(10, { epoch: 3 }));
  for (let i = 1; i < 10; i++) v(vid(10 + i * 0.04, { epoch: 3 }));
  // re-acquisition: new epoch; audio arrives first and is held
  assert.equal(a(aud(50, { epoch: 4, discontinuity: true })).action, 'hold');
  assert.equal(core.waiting, true);
  // non-key video of the new epoch is skipped until the key frame
  assert.equal(v(vid(50.0, { epoch: 4 })).action, 'drop');
  const r = v(vid(50.04, { key: true, discontinuity: true, epoch: 4 }));
  assert.equal(r.timeline, true, 'a new timeline: flush audio, reset the decoder');
  assert.equal(r.epoch, 'drop');      // the audio saw the new epoch first (flag + that epoch); the core was waiting
  // a new epoch without any flag (a PTS jump of the other stream) also restarts
  const n = v(vid(50.08, { epoch: 5 }));
  assert.equal(n.action, 'drop');
  assert.equal(core.waiting, true);
});

test('epoch: without epochs (protocol 1.0) a video discontinuity restarts both, as before', () => {
  const { core, v, a } = setup();
  v(vid(0, { key: true, discontinuity: true }));
  for (let i = 1; i < 5; i++) { v(vid(i * 0.04)); a(aud(i * 0.02)); }
  const r = v(vid(3, { key: true, discontinuity: true }));
  assert.equal(r.timeline, true);
  assert.equal(r.epoch, 'legacy');
  assert.equal(core.stats.timelines, 2);
});
