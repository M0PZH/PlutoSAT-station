import { test } from 'node:test';
import assert from 'node:assert/strict';
import { bufferPolicy } from '../../src/media/buffering.js';
test('automatic preserves original targets and ignores custom input', () => {
  assert.deepEqual(bufferPolicy('auto', 2), {mode:'auto', adaptive:true, audio:0.12, video:0.08});
  assert.equal(bufferPolicy().mode, 'auto');
});
test('custom uses the same bounded fixed target for sound and silent video', () => {
  assert.deepEqual(bufferPolicy('custom', 2), {mode:'custom', adaptive:false, audio:2, video:2});
  assert.equal(bufferPolicy('custom', 8).audio, 3);
  assert.equal(bufferPolicy('custom', 0.001).video, 0.04);
});
