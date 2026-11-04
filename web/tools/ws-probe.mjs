// Development helper: log in, open /ws, subscribe and print what arrives.
//   node tools/ws-probe.mjs [http://127.0.0.1:18080] [password] [seconds] [streams...]
import WebSocket from 'ws';
import { parseFrame } from '../src/api/frames.js';

const [base = 'http://127.0.0.1:18080', password = 'user', secs = '3', ...streams] = process.argv.slice(2);
const r = await fetch(`${base}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password }) });
const { token } = await r.json();
const ws = new WebSocket(`${base.replace(/^http/, 'ws')}/ws?token=${token}`);
const counts = {};
let shown = 0;
ws.on('open', () => ws.send(JSON.stringify({ type: 'subscribe', streams: streams.length ? streams : ['rx0.video', 'rx0.audio', 'rx0.status'] })));
ws.on('message', (data, binary) => {
  if (!binary) {
    const m = JSON.parse(data.toString());
    counts[m.type] = (counts[m.type] || 0) + 1;
    if (m.type !== 'rx.status' || counts[m.type] === 1) console.log('json', JSON.stringify(m).slice(0, 600));
    return;
  }
  const f = parseFrame(new Uint8Array(data));
  const k = `kind${f.kind}`;
  counts[k] = (counts[k] || 0) + 1;
  if (shown++ < 12) {
    const { payload, iq, db, ...rest } = f;
    console.log('bin', JSON.stringify(rest), 'len', payload?.length ?? iq?.length ?? db?.length, payload ? [...payload.subarray(0, 8)].map((b) => b.toString(16)).join(' ') : '');
    if (f.db) { const a = [...f.db].sort((x, y) => x - y); console.log("  dB min", a[0], "median", a[a.length >> 1], "max", a[a.length - 1]); }
  }
});
setTimeout(() => { console.log(counts); process.exit(0); }, +secs * 1000);
