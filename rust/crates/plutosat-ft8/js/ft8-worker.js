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
//             (float) of samples[0], absolute or relative to any multiple of
//             the slot length (e.g. UTC midnight); blocks should be
//             contiguous (see ft8-slots.js for what happens if not)
//   decode    { samples, sampleRate, slot? }  one complete slot (e.g. a WAV file)
//   flush     {}  decode what has been collected of the current slot now
// Messages from the worker:
//   ready     { mode, slotSeconds }
//   decodes   { slot, mode, results: [...], ms }   one per slot that got audio,
//             also when nothing was decoded; results[i].slot = slot
//   error     { message }
import { loadFt8 } from './ft8.js';
import { SlotCollector } from './ft8-slots.js';

let dec = null;
let slots = null; // cuts the audio stream into slots by its time stamps
let queue = Promise.resolve();

function post(type, data = {}) {
  self.postMessage({ type, ...data });
}

function decodeSlot({ slot, samples, sampleRate }) {
  const t0 = performance.now();
  // the module reports whole seconds; FT4 slots start at x.5 s too
  const results = dec.decode(samples, sampleRate, Math.floor(slot)).map((r) => ({ ...r, slot }));
  post('decodes', { slot, mode: dec.mode, results, ms: Math.round(performance.now() - t0) });
}

self.onmessage = (e) => {
  const m = e.data;
  queue = queue.then(async () => {
    try {
      if (m.type === 'init') {
        const mod = await loadFt8(m.wasm);
        dec = mod.decoder(m.mode || 'FT8');
        slots = new SlotCollector({ period: dec.slotSeconds, onSlot: decodeSlot });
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
        slots.push(m.samples, m.sampleRate, m.time);
      } else if (m.type === 'flush') {
        slots.flush();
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
