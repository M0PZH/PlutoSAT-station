import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { Ft8Clock, Ft8Feed, slotStart, utcLabel, decodeRow, DecodeDedupe, pcmToFloat } from '../../src/nb/ft8-time.js';

const T0 = 1762250400;     // 2025-11-04 10:00:00 UTC, a slot boundary (FT8 and FT4)

test('FT8 slots: boundaries every 15 s (FT4 7.5 s), labels in UTC', () => {
  assert.equal(slotStart(T0, 15), T0);
  assert.equal(slotStart(T0 + 14.999, 15), T0);
  assert.equal(slotStart(T0 + 15, 15), T0 + 15);
  assert.equal(slotStart(T0 + 8, 7.5), T0 + 7.5);
  assert.equal(slotStart(T0 - 0.001, 15), T0 - 15);
  assert.equal(utcLabel(T0 + 45), '100045');
});

test('Ft8Clock: UTC of the sample counter from the daemon stamps; late stamps (jitter) do not move it', () => {
  const c = new Ft8Clock({ rate: 12000, window: 10 });
  const S0 = T0 - 3.2;      // UTC of counter 0 (the session opened 3.2 s before the slot)
  const delay = 0.0128;     // demodulator delay (audio_delay_ms)
  let k = 0;
  // stamps: the ring read of each block's last sample, 0..20 ms late, the first ones late
  for (; k < 400; k++) {
    const counter = k * 360, late = k < 5 ? 0.05 : ((k * 7919) % 21) / 1000;
    c.add({ counter, samples: 360, utc: S0 + (counter + 360) / 12000 + delay + late, delay });
  }
  assert.ok(Math.abs(c.origin - S0) < 0.0011, `origin off by ${((c.origin - S0) * 1000).toFixed(2)} ms`);
  assert.ok(Math.abs(c.utcOf(3.2 * 12000) - T0) < 0.0011);
  // the board's sample clock 50 ppm slow against the browser's: the window follows it
  for (; k < 2400; k++) {
    const counter = k * 360;
    c.add({ counter, samples: 360, utc: S0 + ((counter + 360) / 12000) * (1 + 50e-6) + delay, delay });
  }
  const t = (2400 * 360) / 12000;        // 72 s in
  assert.ok(Math.abs(c.utcOf(2400 * 360) - (S0 + t * (1 + 50e-6))) < 0.001);
  // switching from arrival times to daemon stamps starts over
  c.add({ counter: 0, samples: 360, utc: 100, source: 'arrival' });
  assert.equal(c.source, 'arrival');
  assert.equal(c.q.length, 1);
});

test('Ft8Feed: a contiguous stream for the worker; gaps become silence, the estimate moving back drops samples', () => {
  const f = new Ft8Feed({ rate: 12000, period: 15 });
  const blk = (n = 360) => new Float32Array(n).fill(0.25);
  let m = f.push(blk(), T0 + 1);
  assert.equal(f.base, T0 - (T0 % 86400));
  assert.equal(m.length, 1);
  assert.equal(m[0].time, T0 + 1 - f.base);
  assert.equal(m[0].sampleRate, 12000);
  // the next block 30 ms later: no correction
  m = f.push(blk(), T0 + 1.03);
  assert.equal(m.length, 1);
  assert.ok(Math.abs(m[0].time + f.base - (T0 + 1.03)) < 1e-9);
  // within the tolerance (5 ms): left alone, the stream stays contiguous
  m = f.push(blk(), T0 + 1.063);
  assert.ok(Math.abs(m[0].time + f.base - (T0 + 1.06)) < 1e-9);
  // two blocks lost (a counter gap of 720 samples): 60 ms of silence first
  m = f.push(blk(), T0 + 1.15);
  assert.equal(m.length, 2);
  assert.equal(m[0].samples.length, 720);
  assert.ok(m[0].samples.every((x) => x === 0));
  assert.ok(Math.abs(m[1].time + f.base - (T0 + 1.15)) < 1e-9);
  // the clock estimate moved 10 ms back: 120 samples dropped
  m = f.push(blk(), T0 + 1.17);
  assert.equal(m[0].samples.length, 240);
  assert.deepEqual([f.stats.silence, f.stats.dropped], [720, 120]);
  // the stream position only ever advances by what was sent
  let sent = 0;
  const g = new Ft8Feed();
  for (let i = 0; i < 100; i++) for (const x of g.push(blk(), T0 + i * 0.03 + ((i * 37) % 9) / 1000)) sent += x.samples.length;
  assert.ok(Math.abs(g.pos - (T0 - g.base + sent / 12000)) < 1e-9);
  // an outage longer than a slot restarts at the block's time; a step back of > 2 s flushes first
  m = f.push(blk(), T0 + 40);
  assert.equal(m.length, 1);
  assert.equal(m[0].time + f.base, T0 + 40);
  m = f.push(blk(), T0 + 30);
  assert.equal(m[0].type, 'flush');
  assert.equal(m[1].time + f.base, T0 + 30);
  assert.equal(f.stats.restarts, 2);
});

test('decode rows: DecodeList fields, the RF frequency from the dial and mode, de-duplication', () => {
  const r = { mode: 'FT8', slot: T0, dt: 0.12, freq: 1234.6, snr: -15, text: 'CQ DL1ABC JO62', de: 'DL1ABC', suspect: false };
  const usb = decodeRow(r, { dialHz: 739.79e6, mode: 'usb' });
  assert.deepEqual({ time: usb.time, snr: usb.snr, dt: usb.dt, freq: usb.freq, message: usb.message }, { time: T0 * 1000, snr: -15, dt: 0.1, freq: 1234.6, message: 'CQ DL1ABC JO62' });
  assert.ok(Object.is(decodeRow({ ...r, dt: -0.01 }).dt, 0));
  assert.equal(usb.rfHz, 739.79e6 + 1234.6);
  assert.equal(decodeRow(r, { dialHz: 739.79e6, mode: 'lsb' }).rfHz, 739.79e6 - 1234.6);
  assert.equal(decodeRow(r, { dialHz: 739.79e6, mode: 'cw', cwPitch: 700 }).rfHz, 739.79e6 + 534.6);
  assert.equal(decodeRow({ ...r, suspect: true }).info, '?');
  const d = new DecodeDedupe(2);
  assert.equal(d.fresh(usb), true);
  assert.equal(d.fresh(usb), false);
  assert.equal(d.fresh({ ...usb, slot: T0 + 15 }), true);
  assert.deepEqual([...pcmToFloat(new Int16Array([16384, -32768]))], [0.5, -1]);
});

// ---------------------------------------------------------------- the worker path, with the wasm

const crateJs = resolve(import.meta.dirname, '../../../rust/crates/plutosat-ft8/js');
const wasmPath = resolve(crateJs, 'plutosat_ft8.wasm');
const hamui = process.env.HAMUI_DIR ? resolve(process.env.HAMUI_DIR) : resolve(import.meta.dirname, '../../node_modules/hamui');

/**
 * plutosat-ft8's ft8-worker.js, run in this thread behind a Worker-like
 * object (the module talks to `self`, which stays set for it).
 */
async function inlineWorker() {
  const scope = { postMessage: (data) => queueMicrotask(() => w.onmessage?.({ data })) };
  globalThis.self = scope;
  await import(`${resolve(crateJs, 'ft8-worker.js')}?${Math.random()}`);
  const w = {
    onmessage: null, onerror: null, terminated: false,
    postMessage: (data) => { if (!w.terminated) scope.onmessage({ data }); },
    terminate: () => { w.terminated = true; },
  };
  return w;
}

function fakeNb() {
  const state = {
    nbWant: { freq_hz: 739.79e6, mode: 'usb', cw_pitch_hz: 700 }, nbSession: { id: 3, audio_delay_ms: 12.8 }, lnbLo: 9750e6, myCall: 'DL1ABC',
  };
  const events = new Map();
  const store = {
    state, set(p) { Object.assign(state, p); },
    on(n, fn) { (events.get(n) ?? events.set(n, new Set()).get(n)).add(fn); return () => events.get(n).delete(fn); },
    emit(n, d) { for (const fn of events.get(n) ?? []) fn(d); },
  };
  // daemon monotonic µs -> performance seconds: perf = mono - 1000 s
  const station = { serverClock: { toLocal: (us) => us / 1e6 - 1000 } };
  return { store, station, active: true };
}

test('FT8 decode path: synthesized 12 kHz slot -> NbFt8 (clock, feed) -> plutosat-ft8 worker (wasm) -> DecodeList rows', { skip: !existsSync(wasmPath) && 'no plutosat_ft8.wasm (npm run wasm)' }, async () => {
  const bytes = readFileSync(wasmPath);
  const { loadFt8 } = await import(resolve(crateJs, 'ft8.js'));
  const enc = (await loadFt8(bytes)).decoder('FT8');
  const { NbFt8 } = await import('../../src/nb/ft8.js');

  // the session's audio: counter 0 at T0 - 3.2 s; slot T0 carries "CQ DL1ABC JO62" at
  // 1500 Hz, starting 0.5 s after the boundary (dt 0), -10 dB SNR in 2.5 kHz (white noise over 6 kHz)
  const S0 = T0 - 3.2, rate = 12000, total = Math.round((3.2 + 15 + 1) * rate);
  const audio = new Float32Array(total);
  let seed = 11;
  const rnd = () => ((seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) / 4294967296);
  for (let i = 0; i < total; i++) audio[i] = 0.02 * Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());
  const tx = enc.encode('CQ DL1ABC JO62', 1500);
  const start = Math.round((3.2 + 0.5) * rate), amp = 0.02 * Math.sqrt(2 * 2500 / 6000 * 10 ** (-10 / 10));
  for (let i = 0; i < tx.length; i++) audio[start + i] += amp * tx[i];

  const nb = fakeNb();
  const worker = await inlineWorker();
  const ft8 = new NbFt8(nb, { createWorker: () => worker, wasm: bytes });
  ft8.setMode('FT8');
  assert.equal(nb.store.state.ft8State, 'loading');
  await new Promise((r) => setTimeout(r, 200));
  assert.equal(nb.store.state.ft8State, 'running', nb.store.state.ft8Error ?? '');

  const got = [];
  nb.store.on('ft8.decodes', (d) => got.push(d));
  // kind-5 blocks of 360 samples, the daemon's stamp 0..15 ms after the block's last sample
  // (+ the demod delay); the browser's clock: perf = utc - 1.7e9
  const perfOf = (utc) => utc - 1.7e9;
  for (let k = 0; (k + 1) * 360 <= total; k++) {
    const counter = k * 360;
    const pcm = new Int16Array(360);
    for (let i = 0; i < 360; i++) pcm[i] = Math.max(-32768, Math.min(32767, Math.round(audio[counter + i] * 32768)));
    const recvUtc = S0 + (counter + 360) / rate + 0.0128 + ((k * 13) % 16) / 1000;
    const recvUs = (perfOf(recvUtc) + 1000) * 1e6;
    const now = recvUtc + 0.003;
    ft8.push({ session: 3, counter, samples: 360, sampleRate: rate, recvUs, pcm }, { utcNow: now, perfNow: perfOf(now) });
  }
  await new Promise((r) => setTimeout(r, 200));
  const slot = got.find((d) => d.slot === T0);
  assert.ok(slot, `decodes for slot ${T0}: ${JSON.stringify(got.map((d) => d.slot))}`);
  const row = slot.rows.find((x) => x.message === 'CQ DL1ABC JO62');
  assert.ok(row, JSON.stringify(slot.rows));
  assert.ok(Math.abs(row.dt) < 0.1, `dt ${row.dt}`);
  assert.ok(Math.abs(row.freq - 1500) < 3, `freq ${row.freq}`);
  assert.ok(row.snr > -14 && row.snr < -6, `snr ${row.snr}`);
  assert.equal(row.time, T0 * 1000);
  assert.ok(Math.abs(row.rfHz - (9750e6 + 739.79e6 + row.freq)) < 1e-3);
  assert.equal(nb.store.state.ft8Stats.clock, 'daemon');
  assert.ok(ft8.history.includes(row));

  // the DecodeList model: HamUI's parser (what ham:select reports) reads the row's message
  const { parseFt8 } = await import(resolve(hamui, 'src/js/ham/decodes.js'));
  const p = parseFt8(row.message);
  assert.deepEqual([p.cq, p.from, p.grid], [true, 'DL1ABC', 'JO62']);

  // off: the worker is terminated
  ft8.setMode('off');
  assert.equal(worker.terminated, true);
  assert.equal(nb.store.state.ft8State, 'off');
});

test('plutosat-ft8 worker with absolute Unix times: one decodes per slot, the slot cut at its boundary', { skip: !existsSync(wasmPath) && 'no plutosat_ft8.wasm (npm run wasm)' }, async () => {
  const bytes = readFileSync(wasmPath);
  const { loadFt8 } = await import(resolve(crateJs, 'ft8.js'));
  const enc = (await loadFt8(bytes)).decoder('FT4');
  // FT4 at 48 kHz from 2.3 s before slot T0 + 7.5 to 1 s after slot T0 + 15: the block
  // times summed up in floating point at 1.76e9 s (they land a few ulp off the boundaries)
  const rate = 48000, t0 = T0 + 7.5 - 2.3, total = Math.round((2.3 + 7.5 + 1) * rate);
  const audio = new Float32Array(total);
  let seed = 3;
  const rnd = () => ((seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) / 4294967296);
  for (let i = 0; i < total; i++) audio[i] = 0.02 * Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());
  const tx = enc.encode('CQ DL2SIM JO31', 1800);   // 12 kHz: repeat each sample 4 times
  const start = Math.round((2.3 + 0.5) * rate), amp = 0.02 * Math.sqrt(2 * 2500 / 24000 * 10 ** (-6 / 10));
  for (let i = 0; i < tx.length * 4; i++) audio[start + i] += amp * tx[i >> 2];
  const worker = await inlineWorker();
  const got = [];
  worker.onmessage = (e) => got.push(e.data);
  worker.postMessage({ type: 'init', wasm: bytes, mode: 'FT4' });
  let t = t0;
  for (let k = 0; k * 1024 < total; k++) {
    worker.postMessage({ type: 'audio', samples: audio.slice(k * 1024, (k + 1) * 1024), sampleRate: rate, time: t });
    t += 1024 / rate;
  }
  await new Promise((r) => setTimeout(r, 500));
  const slots = got.filter((m) => m.type === 'decodes').map((m) => m.slot);
  assert.deepEqual(slots, [T0, T0 + 7.5], `${JSON.stringify(got.filter((m) => m.type !== 'decodes'))}`);
  const d = got.find((m) => m.type === 'decodes' && m.slot === T0 + 7.5).results.find((r) => r.text === 'CQ DL2SIM JO31');
  assert.ok(d, 'decoded');
  assert.equal(d.slot, T0 + 7.5);
  assert.ok(Math.abs(d.dt) < 0.05, `dt ${d.dt}`);
});

test('daemon decodes (ft8.decodes) fill the list while the browser decoder is off', async () => {
  const { NbFt8 } = await import('../../src/nb/ft8.js');
  const nb = fakeNb();
  const wanted = [];
  nb.station.want = (streams) => { wanted.push(streams); return () => wanted.push('released'); };
  try { globalThis.localStorage?.removeItem?.('plutosat-ft8'); } catch { /* none in node */ }
  const ft8 = new NbFt8(nb, { createWorker: () => ({ postMessage() {}, terminate() {} }) });
  ft8.setMode('off');
  ft8.start();
  assert.deepEqual(wanted, [['ft8']], 'subscribed to the daemon decoder');
  const got = [];
  nb.store.on('ft8.decodes', (d) => got.push(d));
  const m = { type: 'ft8.decodes', slot: T0, mode: 'FT8', freq_hz: 739.544e6, downlink_hz: 10489.544e6,
    decodes: [{ mode: 'FT8', slot: T0, dt: 0.04, freq: 1000, snr: -1, text: 'CQ DL1SIM JO62', de: 'DL1SIM', suspect: false,
      rf_hz: 739.545e6, downlink_hz: 10489.545e6 }] };
  ft8.onDaemon(m);
  ft8.onDaemon(m);   // the same slot again: no new rows
  assert.equal(got.length, 1);
  assert.equal(got[0].source, 'daemon');
  const row = got[0].rows[0];
  assert.deepEqual([row.message, row.time, row.rfHz, row.source], ['CQ DL1SIM JO62', T0 * 1000, 10489.545e6, 'daemon']);
  assert.ok(ft8.history.includes(row));
  ft8.onDaemonStatus({ type: 'ft8.status', state: 'running', mode: 'FT8' });
  assert.equal(nb.store.state.ft8Daemon.state, 'running');
  // the browser's own decoder on: the subscription goes, daemon decodes are ignored
  ft8.setMode('FT8');
  assert.equal(wanted.at(-1), 'released');
  ft8.onDaemon({ ...m, slot: T0 + 15, decodes: [{ ...m.decodes[0], slot: T0 + 15 }] });
  assert.equal(got.length, 1);
  ft8.setMode('off');
});
