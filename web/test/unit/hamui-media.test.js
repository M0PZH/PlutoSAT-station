import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

// The player's glue to hamui/media. The media classes are tested in HamUI;
// this checks that the pinned HamUI still provides what player.js imports and
// uses (the AudioStreamPlayer contract below) and that the worklet it loads is
// valid JavaScript. (Vite aliases 'hamui/media'
// to this source file; HAMUI_DIR picks a local checkout.)
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const media = await import(resolve(hamui, 'src/js/media/index.js'));

test('hamui/media exports everything player.js imports', () => {
  const src = readFileSync(resolve(import.meta.dirname, '../../src/media/player.js'), 'utf8');
  const m = /import\s*\{([^}]*)\}\s*from\s*'hamui\/media'/.exec(src);
  assert.ok(m, "player.js imports from 'hamui/media'");
  const names = m[1].split(',').map((s) => s.trim().split(/\s+as\s+/)[0]).filter(Boolean);
  assert.ok(names.length >= 5);
  for (const n of names) assert.ok(n in media, `hamui/media has no ${n}`);
});

test('the worklet source parses and registers the processor name the player uses', () => {
  const src = media.workletSource();
  assert.doesNotThrow(() => new Function(src));
  assert.ok(src.includes(`registerProcessor('${media.PROCESSOR_NAME}'`));
  assert.equal(media.PTS_HZ, 90000);
});

test('AudioStreamPlayer: arrival is noted on the encoded frame, not on the decoded PCM', () => {
  const asp = new media.AudioStreamPlayer({ target: 0.12 });
  // decoded (or held, then released) PCM pushed with arrival: false leaves the estimate alone
  for (let i = 0; i < 5; i++) asp.push([new Float32Array(960), new Float32Array(960)], { rate: 48000, ticks: i * 1800, arrival: false });
  assert.equal(asp.jitter.t.length, 0);
  // noteArrival(ticks, at): stream time minus arrival; spread over the window is the jitter
  asp.noteArrival(0, 100.0);
  asp.noteArrival(1800, 100.02);
  asp.noteArrival(3600, 100.10);    // 60 ms late
  assert.equal(asp.jitter.t.length, 3);
  assert.ok(Math.abs(asp.jitter.spread - 0.06) < 1e-9);
  // flush() (new timeline, retune) forgets the jitter with the buffer
  asp.flush();
  assert.equal(asp.jitter.t.length, 0);
  assert.equal(asp.position(), null);   // no AudioContext yet: no clock
});

test('AudioStreamPlayer: the user target is the minimum, clamped to 0.04..3 s', () => {
  const asp = new media.AudioStreamPlayer({ target: 0.5 });
  assert.equal(asp.minTarget, 0.5);
  asp.setTarget(0.01); assert.equal(asp.minTarget, 0.04);
  asp.setTarget(3); assert.equal(asp.minTarget, 3);
  asp.setTarget(0.2);
  assert.equal(asp.stats().minTarget, 0.2);
  // no arrivals known yet: the effective target starts with reserve (0.25 s)
  assert.ok(asp.stats().target >= 0.25);
  const fixed = new media.AudioStreamPlayer({ target: 0.2, adaptive: false });
  fixed.setTarget(0.08);
  assert.equal(fixed.stats().target, 0.08);
});

test('analyserLevel: -60..0 dBFS peak as 0..1', () => {
  const fake = (peak) => ({ fftSize: 4, getFloatTimeDomainData(b) { b.fill(0); b[1] = -peak; } });
  assert.equal(media.analyserLevel(fake(1)), 1);
  assert.ok(Math.abs(media.analyserLevel(fake(0.001)) - 0) < 1e-6);    // -60 dBFS (Float32 buffer)
  assert.ok(Math.abs(media.analyserLevel(fake(0.1)) - 2 / 3) < 1e-6);  // -20 dBFS
  assert.equal(media.analyserLevel(fake(0)), 0);
  assert.equal(media.analyserLevel(null), 0);
});
