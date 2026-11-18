// End-to-end check of RADE digital voice receive in headless Chromium
// (playwright-core) against plutosatd --sim. The simulated band has no RADE
// signals, so the test encodes an over with plutosat-rade (Node, the same
// wasm) at 12 kHz and feeds it as kind-5 blocks of the session into the
// page's NbRade (the real path from NbRade.push on: the bundled worker and
// wasm, sync, the decoded speech into its AudioStreamPlayer); the session's
// own blocks are held back meanwhile.
//
//   npm run wasm:rade && npm run build
//   node test/e2e/rade.mjs --daemon ../rust/target/debug/plutosatd [--shots DIR]
//   node test/e2e/rade.mjs --url http://127.0.0.1:18080 --user user   # a running daemon
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';
import { loadRade, readWav } from '../../../rust/crates/plutosat-rade/js/rade.js';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18096';
const USER = args.user ?? 'user';
const SHOTS = args.shots ?? null;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });
const crate = resolve(import.meta.dirname, '../../../rust/crates/plutosat-rade');

let daemon = null;
if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-rade-e2e-'));
  const port = new globalThis.URL(URL0).port || '18096';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, 'admin_password = "admin"',
    '[hardware]', 'mode = "sim"', '',
  ].join('\n'));
  daemon = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => daemon.kill());
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${URL0}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
}

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 200 }); return true; } catch { return false; }
}

// the over: 1 s of silence, the speech, the EOO, 1 s of silence, as 12 kHz int16
const rade = await loadRade(readFileSync(join(crate, 'js/plutosat_rade.wasm')));
const { samples: speech } = readWav(readFileSync(join(crate, 'third_party/rade_c/wav/brian_g8sez.wav')));
const tx = rade.tx({ speechRate: 16000, modemRate: 12000 });
const parts = [new Float32Array(12000), tx.push(speech), tx.end(), new Float32Array(12000)];
const total = parts.reduce((s, p) => s + p.length, 0);
const pcm = new Int16Array(total);
let o = 0;
for (const p of parts) { for (const v of p) pcm[o++] = Math.round(v * 32767); }

const browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
try {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 1000 }, colorScheme: 'dark' });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  await page.goto(URL0);
  await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  await page.fill('.ps-login input[type=password]', USER);
  await page.click('.ps-login button[type=submit]');
  await waitFor(page, () => window.plutosat?.state.conn.state === 'open');
  await page.click('.ps-view button:has-text("Narrowband")');
  check('the view opens a receiver', await waitFor(page, () => window.plutosat.state.nbState === 'open'));
  const sound = '.hd-card[data-type="nb-receiver"] .ps-nb-sound:not([hidden])';
  if (await page.$(sound)) await page.click(sound);
  await page.click('.hd-card[data-type="nb-receiver"] .ps-rade-mode button:has-text("RADE")');
  check('RADE on: the worker loads the wasm', await waitFor(page, () => window.plutosat.state.radeState === 'running'),
    await page.evaluate(() => `${window.plutosat.state.radeState} ${window.plutosat.state.radeError ?? ''}`));
  check('RADE on: USB, the receiver\'s own sound muted', await page.evaluate(() => window.plutosat.state.nbWant.mode === 'usb' && window.plutosat.nb.audio.suppressed));
  const before = await page.evaluate(() => document.querySelector('.ps-rade-text').textContent);
  check('status: listening', before === 'listening for RADE…', before);

  // feed the over in real time (30 ms blocks), the session's own audio held back
  const t0 = Date.now();
  await page.evaluate(async ([b64]) => {
    const raw = atob(b64), bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    const pcm = new Int16Array(bytes.buffer);
    const r = window.plutosat.nb.rade;
    if (!r._push) { r._push = r.push.bind(r); r.push = () => {}; }
    window.radeSeen = { sync: false, text: new Set(), playing: 0, level: 0 };
    const off = window.plutosat.store.watch(['radeStatus'], () => {
      const s = window.plutosat.state.radeStatus;
      if (s.sync) window.radeSeen.sync = true;
      window.radeSeen.text.add(document.querySelector('.ps-rade-text').textContent);
    });
    const start = performance.now();
    for (let c = 0; c + 360 <= pcm.length; c += 360) {
      r._push({ session: 9999, counter: c, samples: 360, sampleRate: 12000, pcm: pcm.slice(c, c + 360) });
      if (c % 3600 === 0 && r.player) {
        if (r.player.stats().playing) window.radeSeen.playing++;
        window.radeSeen.level = Math.max(window.radeSeen.level, r.player.level());
      }
      const due = start + ((c + 360) / 12000) * 1000;
      const wait = due - performance.now();
      if (wait > 0) await new Promise((res) => setTimeout(res, wait));
    }
    await new Promise((res) => setTimeout(res, 500));
    off();
  }, [Buffer.from(pcm.buffer).toString('base64')]);
  const res = await page.evaluate(() => ({
    seen: [...window.radeSeen.text], sync: window.radeSeen.sync, status: window.plutosat.state.radeStatus,
    playing: window.radeSeen.playing, level: window.radeSeen.level, player: window.plutosat.nb.rade.player?.stats?.(),
  }));
  check('in sync during the over (status shows SNR)', res.sync && res.seen.some((t) => t.startsWith('in sync · SNR')), res.seen.filter((t) => t.startsWith('in')).slice(0, 2).join(' | '));
  check('the end of over is received', res.status.overs === 1, JSON.stringify(res.status));
  check('decoded speech: most of the over', res.status.heard > speech.length / 16000 - 1, `${res.status.heard.toFixed(2)} s of ${(speech.length / 16000).toFixed(2)} s, ${((Date.now() - t0) / 1000).toFixed(1)} s wall`);
  check('the speech player played it (audible during the over)', res.playing >= 5 && res.level > 0.1,
    `playing at ${res.playing} of ${Math.floor(total / 3600)} probes, level ${res.level.toFixed(2)}, underruns ${res.player?.underruns}, target ${res.player?.target}`);
  if (SHOTS) await page.screenshot({ path: join(SHOTS, 'rade-desktop.png') });
  await page.click('.hd-card[data-type="nb-receiver"] .ps-rade-mode button:has-text("Off")');
  check('RADE off: the receiver\'s sound back', await page.evaluate(() => window.plutosat.state.radeState === 'off' && !window.plutosat.nb.audio.suppressed));
  check('no page errors', errors.length === 0, errors.slice(0, 3).join(' | '));
} finally {
  await browser.close();
  daemon?.kill();
}
const failed = results.filter((r) => !r.ok);
console.log(`${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
