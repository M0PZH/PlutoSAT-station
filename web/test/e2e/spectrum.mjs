// End-to-end check of the spectrum views at transform lengths other than
// 4096 (FFT core 1.1: 512..4096, api.md 2 "Spectrum", 6.2) in headless
// Chromium (playwright-core) against plutosatd --sim, configured with
// spectrum.fft_len = 1024 and nb.fft_len = 2048.
//
//   npm run build
//   node test/e2e/spectrum.mjs --daemon ../rust/target/debug/plutosatd [--shots DIR]
//
// Steps: the DATV RX wideband spectrum and waterfall get 1024-bin frames
// (the request capped at the source's N) spanning 12 MHz, the simulated
// the narrowband overview gets 2048
// bins over 600 kHz and the zoom its 4096; an admin changes both lengths
// live (overview 1024, wideband 512, back to 4096) and the views follow (the waterfall restarts at the
// new width); no page errors.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18097';
const USER = args.user ?? 'user', ADMIN = args.admin ?? 'admin';
const SHOTS = args.shots ?? null;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

let daemon = null;
if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-spec-e2e-'));
  const port = new globalThis.URL(URL0).port || '18097';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"',
    '[spectrum]', 'fft_len = 1024',
    '[nb]', 'fft_len = 2048',
    '[rx0]', 'sym_rate = 333000', 'offset_hz = 0', 'modcod = "auto"', 'auto_start = true', '',
  ].join('\n'));
  daemon = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => daemon.kill());
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${URL0}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
}

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok, detail }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
const shot = async (page, name) => { if (SHOTS) await page.screenshot({ path: join(SHOTS, `${name}.png`) }); };
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 200 }); return true; } catch { return false; }
}

async function login(pw) {
  const r = await fetch(`${URL0}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: pw }) });
  return (await r.json()).token;
}
async function put(path, body, token) {
  const r = await fetch(`${URL0}${path}`, { method: 'PUT', headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json() };
}

/** The last frame of a store event and what the card's panadapter holds. */
const viewOf = (page, ev, type) => page.evaluate(([e, t]) => new Promise((res) => {
  const off = window.plutosat.store.on(e, (f) => {
    off();
    requestAnimationFrame(() => {
      const pan = document.querySelector(`.hd-card[data-type="${t}"] .ps-pan`)?.psPan;
      res({ bins: f.bins, db: f.db.length, binHz: f.binHz, wf: pan?.waterfall.n ?? null, sp: pan?.spectrum.data?.length ?? null,
        start: pan?.spectrum.dataStart ?? pan?.spectrum.data_start ?? null, span: f.bins * f.binHz });
    });
  });
  setTimeout(() => { off(); res(null); }, 5000);
}), [ev, type]);

const browser = await chromium.launch({ headless: true, args: ['--disable-gpu'] });
let page = null;
try {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 1000 }, colorScheme: 'dark' });
  page = await ctx.newPage();
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error') page.errors.push(m.text()); });
  await page.goto(URL0);
  await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  await page.fill('.ps-login input[type=password]', USER);
  await page.click('.ps-login button[type=submit]');
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="datv-spectrum"]'));
  await waitFor(page, () => window.plutosat.state.conn.state === 'open');

  // ---- DATV RX: the wideband view at 1024
  check('spectrum config: 1024 bins (GET /api/spectrum)', await waitFor(page, () => window.plutosat.state.spectrumCfg?.bins === 1024, null, 5000));
  const w = await viewOf(page, 'spectrum', 'datv-spectrum');
  check('wideband: 1024-bin frames over 12 MHz', w && w.bins === 1024 && w.db === 1024 && Math.abs(w.span - 12e6) < 1, JSON.stringify(w));
  check('wideband: the spectrum and the waterfall hold 1024 bins', w && w.sp === 1024 && w.wf === 1024, JSON.stringify(w));
  const req = await page.evaluate(() => window.plutosat.socket?.subs?.options?.spectrum?.bins ?? null);
  check("wideband: the request is capped at N", req != null && req <= 1024, `bins option ${req}`);
  await shot(page, 'spectrum-1024');

  // ---- Narrowband: the overview at 2048, the zoom 4096
  await page.click('.ps-view button:has-text("Narrowband")');
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="nb-overview"]'));
  check('nb.config: 2048 bins', await waitFor(page, () => window.plutosat.state.nbConfig?.bins === 2048 && window.plutosat.state.nbConfig?.fft_len === 2048, null, 5000));
  const o = await viewOf(page, 'nb.spectrum', 'nb-overview');
  check('overview: 2048-bin frames over 600 kHz', o && o.bins === 2048 && Math.abs(o.span - 600e3) < 1, JSON.stringify(o));
  check('overview: the spectrum and the waterfall hold 2048 bins', o && o.sp === 2048 && o.wf === 2048, JSON.stringify(o));
  check('receiver open', await waitFor(page, () => !!window.plutosat.state.nbSession, null, 8000));
  const z = await viewOf(page, 'nb.zoom', 'nb-zoom');
  check('zoom: its own 4096 bins over 48 kHz', z && z.bins === 4096 && Math.abs(z.span - 48e3) < 1 && z.wf === 4096, JSON.stringify(z));
  await shot(page, 'nb-2048');

  // ---- live: the overview to 1024, then the wideband view to 512
  const tok = await login(ADMIN);
  const r1 = await put('/api/nb', { fft_len: 1024 }, tok);
  check('PUT /api/nb fft_len 1024', r1.status === 200 && r1.body.bins === 1024, JSON.stringify({ s: r1.status, bins: r1.body.bins }));
  check('overview follows: 1024 bins over 600 kHz, the waterfall restarted at 1024', await waitFor(page, () => {
    const pan = document.querySelector('.hd-card[data-type="nb-overview"] .ps-pan')?.psPan;
    return window.plutosat.state.nbConfig?.bins === 1024 && pan?.waterfall.n === 1024 && pan?.spectrum.data?.length === 1024;
  }, null, 8000));
  const o2 = await viewOf(page, 'nb.spectrum', 'nb-overview');
  check('overview: 1024-bin frames over 600 kHz', o2 && o2.bins === 1024 && Math.abs(o2.span - 600e3) < 1, JSON.stringify(o2));
  check('overview: the request follows N', await page.evaluate(() => window.plutosat.socket.subs.options['nb.spectrum']?.bins) === 1024);
  const r2 = await put('/api/spectrum', { fft_len: 512 }, tok);
  check('PUT /api/spectrum fft_len 512', r2.status === 200 && r2.body.fft_len === 512, JSON.stringify({ s: r2.status, n: r2.body.fft_len }));
  await page.click('.ps-view button:has-text("DATV RX")');
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="datv-spectrum"]'));
  check('wideband follows: 512 bins in the spectrum and the waterfall', await waitFor(page, () => {
    const pan = document.querySelector('.hd-card[data-type="datv-spectrum"] .ps-pan')?.psPan;
    return pan?.waterfall.n === 512 && pan?.spectrum.data?.length === 512;
  }, null, 8000));
  await put('/api/spectrum', { fft_len: 4096 }, tok);
  check('back to 4096', await waitFor(page, () => document.querySelector('.hd-card[data-type="datv-spectrum"] .ps-pan')?.psPan?.waterfall.n >= 1024, null, 8000));
  await shot(page, 'spectrum-512-4096');
  check('no page errors', page.errors.length === 0, page.errors.slice(0, 3).join(' | '));
} catch (e) {
  check('no exception', false, e.stack);
} finally {
  await browser.close();
  daemon?.kill();
}
const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length} / ${results.length} passed`);
process.exit(failed.length ? 1 : 0);
