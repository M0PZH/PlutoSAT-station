// Node check of the wasm build (node >= 18):
//   node node-test.mjs [speech.wav] [--native-tx f32 --native-rx f32] [--out DIR]
//                      [--ref-modem tx.wav --ref-features f32]
// Speech -> RADE TX -> modem audio (+ 1 s of silence either side, optional
// AWGN) -> RADE RX -> speech, at the codec's own rates and at the browser's
// (48 kHz speech, 12 kHz narrowband audio), and the real-time factors.
// Pass: feature loss (radae's loss.py) under the limits below and the
// end-of-over frame received. Exit code 1 on a failure.
// --native-*: compare with csrc/build-native.sh's rade_native_test --features-*
// on the same speech. --ref-*: decode the modem WAV of rade_c's own
// rade_tx_wav (-f: its features) to check interoperability.
import { readFile, writeFile } from 'node:fs/promises';
import { loadRade, featureLoss, readWav, writeWav } from './rade.js';

const args = process.argv.slice(2);
const opt = (k) => { const i = args.indexOf(k); return i >= 0 ? args.splice(i, 2)[1] : null; };
const nativeTx = opt('--native-tx'), nativeRx = opt('--native-rx'), outDir = opt('--out');
const refModem = opt('--ref-modem'), refFeatures = opt('--ref-features');
const wavPath = args[0] ?? new URL('../third_party/rade_c/wav/brian_g8sez.wav', import.meta.url);
const rade = await loadRade(await readFile(new URL('./plutosat_rade.wasm', import.meta.url)));
const { samples: speech16k, sampleRate } = readWav(await readFile(wavPath));
if (sampleRate !== 16000) throw new Error('the test speech must be 16 kHz');

let seed = 1;
const rnd = () => ((seed = (seed * 1103515245 + 12345) >>> 0) / 4294967296);
const gauss = () => Math.sqrt(-2 * Math.log(rnd() + 1e-12)) * Math.cos(2 * Math.PI * rnd());

function resampleLinear(x, from, to) {
  // test input only (16 kHz speech -> 48 kHz): linear is fine
  const n = Math.floor(x.length * to / from), y = new Float32Array(n);
  for (let i = 0; i < n; i++) { const t = i * from / to, k = Math.floor(t), f = t - k; y[i] = x[k] * (1 - f) + (x[k + 1] ?? 0) * f; }
  return y;
}

function concat(parts) {
  const n = parts.reduce((s, p) => s + p.length, 0), y = new Float32Array(n);
  let o = 0; for (const p of parts) { y.set(p, o); o += p.length; }
  return y;
}

/** Shifts a real signal by f Hz (Hilbert FIR, 255 taps): a mistuned SSB receiver. */
function shift(x, f, rate) {
  const L = 255, c = (L - 1) / 2, h = new Float32Array(L);
  for (let k = 0; k < L; k++) { const t = k - c; h[k] = t % 2 === 0 ? 0 : 2 / (Math.PI * t) * (0.54 - 0.46 * Math.cos(2 * Math.PI * k / (L - 1))); }
  const y = new Float32Array(x.length);
  for (let i = 0; i < x.length; i++) {
    let q = 0;
    for (let k = 0; k < L; k += 2) if (i - k >= 0) q += h[k] * x[i - k];   // the odd-offset taps (c = 127 is odd)
    const ph = 2 * Math.PI * f * i / rate;
    y[i] = (i >= c ? x[i - c] : 0) * Math.cos(ph) - q * Math.sin(ph);
  }
  return y;
}

function roundTrip({ name, speechRate, modemRate, snrDb = null, gain = 1, freqHz = 0, block = 0.02, limit }) {
  const speech = speechRate === 16000 ? speech16k : resampleLinear(speech16k, 16000, speechRate);
  const tx = rade.tx({ speechRate, modemRate });
  tx.logFeatures();
  const parts = [];
  let t0 = performance.now();
  const bs = Math.round(block * speechRate);
  for (let i = 0; i < speech.length; i += bs) parts.push(tx.push(speech.subarray(i, i + bs)));
  parts.push(tx.end());
  const txMs = performance.now() - t0;
  const modem = concat(parts);
  const lead = new Float32Array(modemRate);
  let ch = concat([lead, modem, lead]);
  if (freqHz) ch = shift(ch, freqHz, modemRate);
  if (gain !== 1) ch = ch.map((v) => v * gain);
  let peak = 0, pow = 0;
  for (const v of modem) { peak = Math.max(peak, Math.abs(v)); pow += v * v; }
  pow /= modem.length;
  if (snrDb != null) {
    const sigma = gain * Math.sqrt(pow / 10 ** (snrDb / 10) * (modemRate / 2) / 3000);
    for (let i = 0; i < ch.length; i++) ch[i] += sigma * gauss();
  }
  const rx = rade.rx({ modemRate, speechRate });
  rx.logFeatures();
  const out = [];
  let eoo = 0, synced = 0, snr = null;
  t0 = performance.now();
  const bm = Math.round(block * modemRate);
  for (let i = 0; i < ch.length; i += bm) {
    const r = rx.push(ch.subarray(i, i + bm));
    out.push(r.audio);
    if (r.eoo) eoo++;
    if (r.sync) { synced++; snr = r.snr; }
  }
  const rxMs = performance.now() - t0;
  const audio = concat(out);
  const sent = tx.logged(), got = rx.logged();
  const { loss, acqTime } = featureLoss(sent, got);
  const dur = speech.length / speechRate;
  const ok = loss < limit && eoo === 1;
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}: loss ${loss.toFixed(3)} (< ${limit}) acq ${acqTime.toFixed(2)} s, eoo ${eoo}, snr est ${snr?.toFixed(1)} dB, `
    + `modem peak ${peak.toFixed(2)} rms ${Math.sqrt(pow).toFixed(3)}, speech out ${(audio.length / speechRate).toFixed(2)} s, `
    + `TX ${txMs.toFixed(0)} ms (RTF ${(txMs / 1000 / dur).toFixed(3)}), RX ${rxMs.toFixed(0)} ms (RTF ${(rxMs / 1000 / (ch.length / modemRate)).toFixed(3)})`);
  tx.free(); rx.free();
  return { ok, sent, got, modem: ch, audio };
}

let fail = 0;
const base = roundTrip({ name: '16 kHz speech / 8 kHz modem, clean', speechRate: 16000, modemRate: 8000, limit: 0.15 });
fail += !base.ok;
fail += !roundTrip({ name: '48 kHz speech / 12 kHz modem (browser), clean', speechRate: 48000, modemRate: 12000, limit: 0.15 }).ok;
fail += !roundTrip({ name: '48 kHz speech / 48 kHz modem, clean', speechRate: 48000, modemRate: 48000, limit: 0.15 }).ok;
fail += !roundTrip({ name: '16 kHz / 8 kHz, AWGN 3 dB SNR (3 kHz)', speechRate: 16000, modemRate: 8000, snrDb: 3, limit: 0.3 }).ok;
fail += !roundTrip({ name: '16 kHz / 8 kHz, -30 dB level, AWGN 3 dB', speechRate: 16000, modemRate: 8000, snrDb: 3, gain: 0.03, limit: 0.3 }).ok;
fail += !roundTrip({ name: '16 kHz / 8 kHz, mistuned +45 Hz', speechRate: 16000, modemRate: 8000, freqHz: 45, limit: 0.15 }).ok;
fail += !roundTrip({ name: '16 kHz / 8 kHz, mistuned -45 Hz', speechRate: 16000, modemRate: 8000, freqHz: -45, limit: 0.15 }).ok;

if (nativeTx && nativeRx) {
  // the host reference build (csrc/build-native.sh) on the same input
  const nt = new Float32Array((await readFile(nativeTx)).buffer.slice(0));
  const nr = new Float32Array((await readFile(nativeRx)).buffer.slice(0));
  let dtx = 0, drx = 0;
  for (let i = 0; i < Math.min(nt.length, base.sent.length); i++) dtx = Math.max(dtx, Math.abs(nt[i] - base.sent[i]));
  for (let i = 0; i < Math.min(nr.length, base.got.length); i++) drx = Math.max(drx, Math.abs(nr[i] - base.got[i]));
  const l = featureLoss(base.sent, nr).loss;
  console.log(`native reference: TX features ${nt.length / 36} vs ${base.sent.length / 36} frames, max |diff| ${dtx.toExponential(2)}; `
    + `RX ${nr.length / 36} vs ${base.got.length / 36} frames, max |diff| ${drx.toExponential(2)}; loss(wasm TX, native RX) ${l.toFixed(3)}`);
}
if (refModem && refFeatures) {
  const ref = new Float32Array((await readFile(refFeatures)).buffer.slice(0));
  const { samples, sampleRate: r } = readWav(await readFile(refModem));
  const rx = rade.rx({ modemRate: r, speechRate: 16000 });
  rx.logFeatures();
  let eoo = 0;
  for (let i = 0; i < samples.length; i += 160) eoo += rx.push(samples.subarray(i, i + 160)).eoo;
  for (let i = 0; i < 20; i++) eoo += rx.push(new Float32Array(160)).eoo;
  const { loss, acqTime } = featureLoss(ref, rx.logged());
  let d = 0, sum = 0, n = 0;
  for (let i = 0; i < Math.min(ref.length, base.sent.length); i++) {
    if (i % 36 >= 20) continue;
    const e = Math.abs(ref[i] - base.sent[i]);
    d = Math.max(d, e); sum += e; n++;
  }
  const ok = loss < 0.15 && eoo === 1;
  fail += !ok;
  console.log(`${ok ? 'PASS' : 'FAIL'} rade_c rade_tx_wav -> wasm RX: loss ${loss.toFixed(3)} acq ${acqTime.toFixed(2)} s eoo ${eoo}; `
    + `TX features rade_c vs wasm: mean |diff| ${(sum / n).toExponential(1)}, max ${d.toFixed(2)} (rade_c used opus's x86 AVX2 kernels)`);
  rx.free();
}
if (outDir) {
  await writeFile(`${outDir}/wasm_modem_8k.wav`, writeWav(base.modem, 8000));
  await writeFile(`${outDir}/wasm_speech_16k.wav`, writeWav(base.audio, 16000));
  await writeFile(`${outDir}/wasm_features_tx.f32`, new Uint8Array(base.sent.buffer));
  await writeFile(`${outDir}/wasm_features_rx.f32`, new Uint8Array(base.got.buffer));
}
process.exit(fail ? 1 : 0);
