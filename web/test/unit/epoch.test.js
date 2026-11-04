import { test } from 'node:test';
import assert from 'node:assert/strict';
import { resolve } from 'node:path';

// The timeline-epoch rules player.js relies on (protocol 1.1, api.md 3.4),
// as HamUI's SyncCore implements them (the pinned source, as the player uses it).
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const { SyncCore } = await import(resolve(hamui, 'src/js/media/index.js'));

const PTS = 90000;
const vid = (t, o = {}) => ({ pts: Math.round(t * PTS), dts: null, key: false, discontinuity: false, ...o });
const aud = (t, o = {}) => ({ pts: Math.round(t * PTS), discontinuity: false, ...o });
const AUD_DUR = 0.02 * PTS;

function setup() {
  const core = new SyncCore();
  return { core, v: (f) => core.video(f), a: (f) => core.audio(f, AUD_DUR) };
}

test('epoch: the first key frame starts the timeline', () => {
  const { v, a } = setup();
  assert.equal(a(aud(0.0, { epoch: 1, discontinuity: true })).action, 'hold');
  const r = v(vid(0.0, { key: true, discontinuity: true, epoch: 1 }));
  assert.equal(r.action, 'decode');
  assert.equal(r.timeline, true);
  assert.equal(r.release.length, 1);
});

test('epoch: a queue drop (flag, same epoch) keeps the timeline and the audio; video resyncs at the key frame', () => {
  const { core, v, a } = setup();
  v(vid(0, { key: true, discontinuity: true, epoch: 3 }));
  for (let i = 1; i < 25; i++) { v(vid(i * 0.04, { epoch: 3 })); a(aud(i * 0.02, { epoch: 3 })); }
  const timelines = core.stats.timelines;
  // the server dropped 2 s of video (whole GOPs): the next video is a key frame with the flag, PTS 2 s later
  const r = v(vid(3.0, { key: true, discontinuity: true, epoch: 3 }));
  assert.equal(r.action, 'decode');
  assert.equal(r.timeline, false, 'no new timeline: audio keeps playing');
  assert.equal(r.resync, true, 'the decoder restarts at this key frame');
  assert.equal(core.stats.timelines, timelines);
  // a drop that ends on a delta frame: video waits for the key frame, audio plays on
  assert.equal(v(vid(5.0, { discontinuity: true, epoch: 3 })).action, 'drop');
  assert.equal(a(aud(0.5, { epoch: 3 })).action, 'decode');
  assert.equal(v(vid(5.04, { key: true, epoch: 3 })).resync, true);
  // an audio drop (flag, same epoch, PTS 1.5 s on) is only a gap, not a new timeline
  const g = a(aud(2.0, { epoch: 3, discontinuity: true }));
  assert.equal(g.action, 'decode');
  assert.equal(g.timeline, false);
  assert.equal(core.waiting, false);
  assert.equal(core.stats.videoResyncs, 2);
});

test('epoch: a new epoch resets both (audio waits for the key frame of the new timeline); stale frames are dropped', () => {
  const { core, v, a } = setup();
  v(vid(10, { key: true, discontinuity: true, epoch: 3 }));
  a(aud(10, { epoch: 3 }));
  for (let i = 1; i < 10; i++) v(vid(10 + i * 0.04, { epoch: 3 }));
  // re-acquisition: new epoch; audio arrives first and is held
  assert.equal(a(aud(50, { epoch: 4, discontinuity: true })).action, 'hold');
  assert.equal(core.waiting, true);
  // a late frame of the old epoch is dropped
  assert.equal(v(vid(10.5, { epoch: 3 })).action, 'drop');
  assert.equal(core.stats.stale, 1);
  // non-key video of the new epoch is skipped until the key frame
  assert.equal(v(vid(50.0, { epoch: 4 })).action, 'drop');
  const r = v(vid(50.04, { key: true, discontinuity: true, epoch: 4 }));
  assert.equal(r.timeline, true, 'a new timeline: flush audio, reset the decoder');
  // a new epoch without any flag also restarts
  assert.equal(v(vid(50.08, { epoch: 5 })).action, 'drop');
  assert.equal(core.waiting, true);
  assert.equal(core.epoch, 5);
});

test('epoch: without epochs (protocol 1.0) a video discontinuity restarts both, as before', () => {
  const { core, v, a } = setup();
  v(vid(0, { key: true, discontinuity: true }));
  for (let i = 1; i < 5; i++) { v(vid(i * 0.04)); a(aud(i * 0.02)); }
  const r = v(vid(3, { key: true, discontinuity: true }));
  assert.equal(r.timeline, true);
  assert.equal(core.stats.timelines, 2);
});
