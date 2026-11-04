// Node check of the wasm build (node >= 18): node node-test.mjs [file.wav]
import { readFile } from 'node:fs/promises';
import { loadFt8, readWav } from './ft8.js';

const ft8 = await loadFt8(await readFile(new URL('./plutosat_ft8.wasm', import.meta.url)));
const dec = ft8.decoder('FT8');
let samples, rate;
if (process.argv[2]) {
  ({ samples, sampleRate: rate } = readWav((await readFile(process.argv[2])).buffer));
} else {
  // synthetic: one -12 dB signal in noise
  rate = 12000;
  samples = new Float32Array(180000);
  let seed = 7;
  const rnd = () => ((seed = (seed * 1103515245 + 12345) >>> 0) / 4294967296);
  for (let i = 0; i < samples.length; i++) samples[i] = Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());
  const tx = dec.encode('CQ K1ABC FN42', 1200);
  const amp = Math.sqrt(2 * 2500 / 6000 * Math.pow(10, -12 / 10));
  for (let i = 0; i < tx.length; i++) samples[6000 + i] += amp * tx[i];
}
for (let k = 0; k < 3; k++) {
  const t0 = performance.now();
  const r = dec.decode(samples, rate, 0);
  console.log(`${(performance.now() - t0).toFixed(0)} ms:`, r.map((d) => `${d.snr} ${d.dt.toFixed(1)} ${Math.round(d.freq)} ${d.text}`).join(' | '));
}
