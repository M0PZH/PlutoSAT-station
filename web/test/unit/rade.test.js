import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { radeStatusText } from '../../src/nb/rade.js';

const crateJs = resolve(import.meta.dirname, '../../../rust/crates/plutosat-rade/js');
const wasmPath = resolve(crateJs, 'plutosat_rade.wasm');
const noWasm = !existsSync(wasmPath) && 'no plutosat_rade.wasm (npm run wasm:rade)';
// the end-to-end case also reads a reference recording from the fetched RADE sources
const speechWav = resolve(crateJs, '../third_party/rade_c/wav/peter.wav');
const noSpeech = noWasm || (!existsSync(speechWav) && 'no RADE sources (npm run wasm:rade fetches them)');
const settle = (ms = 0) => new Promise((r) => setTimeout(r, ms));

/** plutosat-rade's rade-worker.js, run in this thread behind a Worker-like object. */
async function inlineWorker() {
  const scope = { postMessage: (data) => queueMicrotask(() => w.onmessage?.({ data })) };
  globalThis.self = scope;
  await import(`${resolve(crateJs, 'rade-worker.js')}?${Math.random()}`);
  const w = {
    onmessage: null, onerror: null, terminated: false,
    postMessage: (data) => { if (!w.terminated) scope.onmessage({ data }); },
    terminate: () => { w.terminated = true; },
  };
  return w;
}

function fakeNb() {
  const state = { nbWant: { mode: 'usb' }, nbVolume: 0.5, nbMuted: false };
  const store = { state, set(p) { Object.assign(state, p); } };
  return { store, active: true, audio: { running: false, suppressed: false } };
}

function fakePlayer() {
  return { chunks: [], volume: 1, muted: false, push(a, o) { this.chunks.push({ n: a.length, ...o }); }, flush() {}, start: () => Promise.resolve() };
}

test('radeStatusText', () => {
  const s = { radeOn: true, radeState: 'running', radeStatus: { sync: false, overs: 0 } };
  assert.equal(radeStatusText({ radeOn: false }), 'off');
  assert.equal(radeStatusText({ ...s, radeState: 'loading' }), 'loading the decoder…');
  assert.equal(radeStatusText({ ...s, radeState: 'error', radeError: 'x' }), 'error: x');
  assert.equal(radeStatusText(s), 'listening for RADE…');
  assert.equal(radeStatusText({ ...s, radeStatus: { sync: false, overs: 2 } }), 'no signal · 2 overs heard');
  assert.equal(radeStatusText({ ...s, radeStatus: { sync: true, snr: 7.6, freqOffset: -3.2 } }), 'in sync · SNR 8 dB · -3 Hz');
});

test('NbRade without a module: an error state, the receiver\'s sound not muted', async () => {
  const { NbRade } = await import('../../src/nb/rade.js');
  const nb = fakeNb();
  const w = { postMessage() {}, terminate() { this.terminated = true; } };
  const rade = new NbRade(nb, { createWorker: () => w, createPlayer: fakePlayer });
  rade.setOn(true);
  assert.equal(nb.store.state.radeState, 'loading');
  assert.equal(nb.audio.suppressed, true);
  w.onerror({ message: 'boom' });
  assert.equal(nb.store.state.radeState, 'error');
  assert.equal(nb.audio.suppressed, false);
  assert.equal(w.terminated, true);
});

test('RADE receive path: RADE TX (wasm) -> 12 kHz int16 kind-5 blocks -> NbRade -> worker -> decoded speech', { skip: noSpeech }, async () => {
  const bytes = readFileSync(wasmPath);
  const { loadRade, readWav, featureLoss } = await import(resolve(crateJs, 'rade.js'));
  const { NbRade } = await import('../../src/nb/rade.js');
  const mod = await loadRade(bytes);
  const { samples: speech } = readWav(readFileSync(speechWav));

  // the transmitted over at 12 kHz (as the narrowband receiver hands it out), 0.5 s of silence either side
  const tx = mod.tx({ speechRate: 16000, modemRate: 12000 });
  tx.logFeatures();
  const parts = [new Float32Array(6000), tx.push(speech), tx.end(), new Float32Array(6000)];
  const sent = tx.logged();
  const n = parts.reduce((s, p) => s + p.length, 0), audio = new Float32Array(n);
  let o = 0; for (const p of parts) { audio.set(p, o); o += p.length; }

  const nb = fakeNb();
  const player = fakePlayer();
  const worker = await inlineWorker();
  const rade = new NbRade(nb, { createWorker: () => worker, wasm: bytes, createPlayer: () => player });
  rade.setOn(true);
  let sync = false, rxFeatures = null;
  const onMsg = worker.onmessage;
  worker.onmessage = (e) => { onMsg(e); if (e.data.type === 'rx' && e.data.sync) sync = true; };
  for (let k = 0; (k + 1) * 360 <= n; k++) {
    const pcm = new Int16Array(360);
    for (let i = 0; i < 360; i++) pcm[i] = Math.round(audio[k * 360 + i] * 32767);
    rade.push({ session: 7, counter: k * 360, samples: 360, sampleRate: 12000, pcm });
  }
  await settle(50);
  assert.equal(nb.store.state.radeState, 'running', nb.store.state.radeError ?? '');
  assert.ok(sync, 'the receiver synced');
  assert.equal(nb.store.state.radeStatus.overs, 1, 'the end of over was received');
  const heard = player.chunks.reduce((s, c) => s + c.n, 0) / 16000;
  assert.ok(heard > speech.length / 16000 - 0.8, `decoded ${heard.toFixed(2)} s of ${(speech.length / 16000).toFixed(2)} s`);
  // the stream times of the chunks are back to back
  for (let i = 1; i < player.chunks.length; i++) {
    assert.ok(Math.abs(player.chunks[i].time - player.chunks[i - 1].time - player.chunks[i - 1].n / 16000) < 1e-9);
  }
  // the same blocks straight through the module: the feature loss of the path
  const rx = mod.rx({ modemRate: 12000, speechRate: 16000 });
  rx.logFeatures();
  for (let k = 0; (k + 1) * 360 <= n; k++) rx.push(Float32Array.from(audio.subarray(k * 360, k * 360 + 360), (v) => Math.round(v * 32767) / 32768));
  rxFeatures = rx.logged();
  const { loss } = featureLoss(sent, rxFeatures);
  assert.ok(loss < 0.15, `loss ${loss}`);
  rade.setOn(false);
  assert.equal(worker.terminated, true);
  assert.equal(nb.audio.suppressed, false);
});

test('RadeTxEncoder: 48 kHz speech -> 12 kHz modem audio in 120 ms frames, in order; end() adds the last and the EOO frame', { skip: noWasm }, async () => {
  const bytes = readFileSync(wasmPath);
  const { RadeTxEncoder } = await import('../../src/nb/rade-tx.js');
  const worker = await inlineWorker();
  const enc = new RadeTxEncoder({ inputRate: 48000, outputRate: 12000, createWorker: () => worker, wasm: bytes });
  await enc.ready;
  // 1 s of a 200 Hz buzz in 20 ms blocks
  const outs = await Promise.all(Array.from({ length: 50 }, (_, k) => enc.encode(Float32Array.from({ length: 960 }, (_, i) => 0.3 * Math.sin(2 * Math.PI * 200 * (k * 960 + i) / 48000)))));
  const lens = outs.map((x) => x.length);
  // 1 s = 8 modem frames of 1440 samples (the 9th is not complete)
  assert.equal(lens.reduce((a, b) => a + b, 0), 8 * 1440);
  assert.ok(lens.every((l) => l === 0 || l === 1440 || l === 1441 || l === 1439), JSON.stringify(lens));
  const tail = await enc.end();
  // the zero-padded last frame (120 ms) + the EOO frame (1152 samples at 8 kHz = 144 ms)
  assert.ok(Math.abs(tail.length - (1440 + 1728)) <= 2, `tail ${tail.length}`);
  let peak = 0;
  for (const x of outs) for (const v of x) peak = Math.max(peak, Math.abs(v));
  assert.ok(peak > 0.3 && peak < 0.9, `peak ${peak}`);
  enc.close();
  await assert.rejects(enc.encode(new Float32Array(10)));
});
