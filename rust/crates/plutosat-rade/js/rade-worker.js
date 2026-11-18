// plutosat-rade Worker (module worker): RADE V1 receive and transmit off
// the page's main thread.
//
//   const w = new Worker(new URL('./rade-worker.js', import.meta.url), { type: 'module' });
//   w.postMessage({ type: 'init', wasm: new URL('./plutosat_rade.wasm', import.meta.url).href,
//                   rx: { modemRate: 12000, speechRate: 16000 } });
//   w.postMessage({ type: 'rx', samples });          // Float32Array of receiver audio, repeatedly
//   w.onmessage = (e) => { if (e.data.type === 'rx') play(e.data.audio); };
//
// Messages to the worker:
//   init    { wasm, rx?: { modemRate, speechRate }, tx?: { speechRate, modemRate } }
//           (re-sent to change rates: the streams start over)
//   rx      { samples: Float32Array, id? }   receiver audio (modemRate)
//   tx      { samples: Float32Array, id? }   speech (speechRate)
//   txEnd   { id? }                          end of over: last frame + EOO frame
//   rxReset {}                               forget the receiver's state (e.g. retuned)
// Messages from the worker:
//   ready   { rx: bool, tx: bool }
//   rx      { id, audio: Float32Array (speechRate), sync, snr, freqOffset, eoo, ms }
//           one per rx message; audio is empty while not in sync and between
//           the 120 ms modem frames
//   tx      { id, modem: Float32Array (modemRate), end: bool, ms }   one per tx / txEnd
//   error   { message }
import { loadRade } from './rade.js';

let rade = null;
let rx = null, tx = null;
let rxCfg = null;
let queue = Promise.resolve();

function post(type, data = {}, transfer = []) {
  self.postMessage({ type, ...data }, transfer);
}

self.onmessage = (e) => {
  const m = e.data;
  queue = queue.then(async () => {
    try {
      if (m.type === 'init') {
        rade ??= await loadRade(m.wasm);
        rx?.free(); tx?.free();
        rx = m.rx ? rade.rx(m.rx) : null;
        tx = m.tx ? rade.tx(m.tx) : null;
        rxCfg = m.rx ?? null;
        post('ready', { rx: !!rx, tx: !!tx });
      } else if (!rade) {
        throw new Error('not initialised');
      } else if (m.type === 'rx') {
        if (!rx) throw new Error('RADE RX not configured');
        const t0 = performance.now();
        const r = rx.push(m.samples);
        post('rx', { id: m.id, ...r, ms: performance.now() - t0 }, [r.audio.buffer]);
      } else if (m.type === 'rxReset') {
        if (rx) { rx.free(); rx = rade.rx(rxCfg); }
      } else if (m.type === 'tx' || m.type === 'txEnd') {
        if (!tx) throw new Error('RADE TX not configured');
        const t0 = performance.now();
        const modem = m.type === 'tx' ? tx.push(m.samples) : tx.end();
        post('tx', { id: m.id, modem, end: m.type === 'txEnd', ms: performance.now() - t0 }, [modem.buffer]);
      }
    } catch (err) {
      post('error', { message: String(err && err.message || err) });
    }
  });
};
