// plutosat-ft8 decoding Worker (module worker):
//
//   const w = new Worker(new URL('./ft8-worker.js', import.meta.url), { type: 'module' });
//   w.postMessage({ type: 'init', wasm: new URL('./plutosat_ft8.wasm', import.meta.url).href, mode: 'FT8' });
//   w.postMessage({ type: 'audio', samples, sampleRate, time });   // repeatedly
//   w.onmessage = (e) => { if (e.data.type === 'decodes') show(e.data.results); };
//
// Messages to the worker:
//   init      { wasm, mode: 'FT8' | 'FT4', config?: {...}, calls?: [...] }
//   config    { config: { freqMin, freqMax, passes, maxCandidates, osdOrder } }
//   addCall   { call }
//   audio     { samples: Float32Array, sampleRate, time }  time = UTC seconds
//             (float) of samples[0]; blocks must be contiguous
//   decode    { samples, sampleRate, slot? }  one complete slot (e.g. a WAV file)
//   flush     {}  decode what has been collected of the current slot now
// Messages from the worker:
//   ready     { mode, slotSeconds }
//   decodes   { slot, mode, results: [...], ms }   one per slot, also when empty
//   error     { message }
import { loadFt8 } from './ft8.js';

let dec = null;
let slot = null; // UTC start of the slot being collected
let collected = 0; // samples pushed for it
let rate = 0;
let queue = Promise.resolve();

function post(type, data = {}) {
  self.postMessage({ type, ...data });
}

function finishSlot() {
  if (slot === null || collected === 0) return;
  const t0 = performance.now();
  const results = dec.decodeBuffer(slot);
  post('decodes', { slot, mode: dec.mode, results, ms: Math.round(performance.now() - t0) });
  collected = 0;
}

function onAudio({ samples, sampleRate, time }) {
  const period = dec.slotSeconds;
  if (rate !== sampleRate) {
    // rate change: start over
    collected = 0;
    slot = null;
    rate = sampleRate;
  }
  let offset = 0;
  while (offset < samples.length) {
    const t = time + offset / sampleRate;
    const s = Math.floor(t / period + 1e-9) * period;
    if (slot === null || s !== slot) {
      finishSlot();
      slot = s;
      // joined mid-slot: pad from the slot boundary with silence
      const missing = Math.round((t - s) * sampleRate);
      if (missing > 0 && missing < period * sampleRate) dec.push(new Float32Array(missing), sampleRate);
      collected = Math.max(missing, 0);
    }
    const left = Math.round((slot + period - t) * sampleRate);
    const n = Math.max(1, Math.min(samples.length - offset, left));
    collected = dec.push(samples.subarray(offset, offset + n), sampleRate);
    offset += n;
    if (collected >= Math.round(period * sampleRate)) {
      finishSlot();
      slot = null;
    }
  }
}

self.onmessage = (e) => {
  const m = e.data;
  queue = queue.then(async () => {
    try {
      if (m.type === 'init') {
        const mod = await loadFt8(m.wasm);
        dec = mod.decoder(m.mode || 'FT8');
        if (m.config) dec.configure(m.config);
        for (const c of m.calls || []) dec.addCall(c);
        post('ready', { mode: dec.mode, slotSeconds: dec.slotSeconds });
      } else if (!dec) {
        throw new Error('not initialised');
      } else if (m.type === 'config') {
        dec.configure(m.config);
      } else if (m.type === 'addCall') {
        dec.addCall(m.call);
      } else if (m.type === 'audio') {
        onAudio(m);
      } else if (m.type === 'flush') {
        finishSlot();
        slot = null;
      } else if (m.type === 'decode') {
        const t0 = performance.now();
        const results = dec.decode(m.samples, m.sampleRate, m.slot || 0);
        post('decodes', { slot: m.slot || 0, mode: dec.mode, results, ms: Math.round(performance.now() - t0) });
      }
    } catch (err) {
      post('error', { message: String(err && err.message || err) });
    }
  });
};
