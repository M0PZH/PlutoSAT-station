// A synthesized FT8 / FT4 slot for the end-to-end test: 12 kHz int16 audio
// with the given messages over white noise, encoded by plutosat-ft8's wasm
// (the --sim transponder has no FT8 signals).
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const js = resolve(import.meta.dirname, '../../../rust/crates/plutosat-ft8/js');

/**
 * @param {Array<{text: string, freq: number, snr: number}>} signals  SNR in 2500 Hz
 * @param {{mode?: 'FT8'|'FT4', lead?: number, tail?: number}} o  seconds of audio before the slot and after it
 * @returns {Promise<Int16Array>}  lead + one slot + tail; the slot starts at sample lead * 12000
 */
export async function ft8Slot(signals, { mode = 'FT8', lead = 3.2, tail = 1, seed = 5 } = {}) {
  const { loadFt8 } = await import(resolve(js, 'ft8.js'));
  const dec = (await loadFt8(readFileSync(resolve(js, 'plutosat_ft8.wasm')))).decoder(mode);
  const rate = 12000, period = mode === 'FT4' ? 7.5 : 15, sigma = 0.03;
  const n = Math.round((lead + period + tail) * rate);
  const x = new Float32Array(n);
  let s = seed;
  const rnd = () => ((s = (Math.imul(s, 1103515245) + 12345) >>> 0) / 4294967296);
  for (let i = 0; i < n; i++) x[i] = sigma * Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());
  for (const g of signals) {
    const tx = dec.encode(g.text, g.freq);
    const amp = sigma * Math.sqrt((2 * 2500) / 6000 * 10 ** (g.snr / 10));
    const at = Math.round((lead + 0.5) * rate);
    for (let i = 0; i < tx.length && at + i < n; i++) x[at + i] += amp * tx[i];
  }
  const out = new Int16Array(n);
  for (let i = 0; i < n; i++) out[i] = Math.max(-32768, Math.min(32767, Math.round(x[i] * 32768)));
  return out;
}
