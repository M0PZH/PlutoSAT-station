// Builds plutosat_ft8.wasm (the FT8 / FT4 decoder, ../rust/crates/plutosat-ft8)
// with cargo before `npm run build`, `npm run dev` and `npm test`; the page
// imports it from the crate's js/ directory (gitignored there). Needs Rust
// with the wasm32-unknown-unknown target (rustup target add
// wasm32-unknown-unknown). Without cargo an existing build is used.
import { spawnSync } from 'node:child_process';
import { existsSync, statSync } from 'node:fs';
import { resolve } from 'node:path';

const crate = resolve(import.meta.dirname, '../../rust/crates/plutosat-ft8');
const wasm = resolve(crate, 'js/plutosat_ft8.wasm');
const r = spawnSync('sh', [resolve(crate, 'js/build-wasm.sh')], { stdio: ['ignore', 'ignore', 'pipe'], encoding: 'utf8' });
if (r.status === 0) {
  console.log(`plutosat_ft8.wasm: ${(statSync(wasm).size / 1024).toFixed(0)} kB`);
} else if (existsSync(wasm)) {
  console.warn(`plutosat_ft8.wasm not rebuilt (cargo failed or missing), using the existing build:\n${(r.stderr || r.error?.message || '').trim().split('\n').slice(-3).join('\n')}`);
} else {
  console.error(`plutosat_ft8.wasm could not be built:\n${r.stderr || r.error?.message || ''}`);
  process.exit(1);
}
