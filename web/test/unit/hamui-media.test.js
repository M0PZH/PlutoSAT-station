import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

// The player's glue to hamui/media. The media classes are tested in HamUI;
// this checks that the pinned HamUI still provides what player.js imports and
// that the worklet it loads is valid JavaScript. (Vite aliases 'hamui/media'
// to this source file; HAMUI_DIR picks a local checkout.)
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');
const media = await import(resolve(hamui, 'src/js/media/index.js'));

test('hamui/media exports everything player.js imports', () => {
  const src = readFileSync(resolve(import.meta.dirname, '../../src/media/player.js'), 'utf8');
  const m = /import\s*\{([^}]*)\}\s*from\s*'hamui\/media'/.exec(src);
  assert.ok(m, "player.js imports from 'hamui/media'");
  const names = m[1].split(',').map((s) => s.trim().split(/\s+as\s+/)[0]).filter(Boolean);
  assert.ok(names.length >= 10);
  for (const n of names) assert.ok(n in media, `hamui/media has no ${n}`);
});

test('the worklet source parses and registers the processor name the player uses', () => {
  const src = media.workletSource();
  assert.doesNotThrow(() => new Function(src));
  assert.ok(src.includes(`registerProcessor('${media.PROCESSOR_NAME}'`));
  assert.equal(media.PTS_HZ, 90000);
});
