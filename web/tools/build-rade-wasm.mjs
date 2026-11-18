// Builds plutosat_rade.wasm (RADE V1 digital voice, ../rust/crates/plutosat-rade)
// before `npm run build`, `npm run dev` and `npm test`, like the FT8 module.
// It needs the third-party C sources (rade_c, opus: ~270 MB of downloads,
// ~80 MB unpacked), clang with the wasm32 target and llvm-ar, so it only
// builds where the sources are present; `npm run wasm:rade` (or this script
// with --fetch) downloads them first. Without a build the page still works:
// turning RADE on reports that the module is missing.
import { spawnSync } from 'node:child_process';
import { existsSync, statSync } from 'node:fs';
import { resolve } from 'node:path';

const crate = resolve(import.meta.dirname, '../../rust/crates/plutosat-rade');
const wasm = resolve(crate, 'js/plutosat_rade.wasm');
const fetch = process.argv.includes('--fetch');
if (!fetch && !existsSync(resolve(crate, 'third_party/.complete'))) {
  console.warn(existsSync(wasm) ? 'plutosat_rade.wasm: sources not fetched, using the existing build'
    : 'plutosat_rade.wasm not built (RADE voice off): run `npm run wasm:rade` to fetch the sources and build it');
  process.exit(0);
}
const r = spawnSync('sh', [resolve(crate, 'js/build-wasm.sh')], { stdio: ['ignore', 'ignore', 'pipe'], encoding: 'utf8' });
if (r.status === 0) {
  console.log(`plutosat_rade.wasm: ${(statSync(wasm).size / 1024).toFixed(0)} kB`);
} else {
  const tail = (r.stderr || r.error?.message || '').trim().split('\n').slice(-3).join('\n');
  console.warn(`plutosat_rade.wasm not rebuilt (build failed${existsSync(wasm) ? ', using the existing build' : ''}):\n${tail}`);
  if (fetch) process.exit(1);
}
