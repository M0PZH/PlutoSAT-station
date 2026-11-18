// End-to-end check of the NB TX view in headless Chromium (playwright-core)
// against plutosatd --sim, whose simulated iqtx core plays into the
// simulated narrowband receiver (api.md 8.5).
//
//   npm run build
//   node test/e2e/nbtx.mjs --daemon ../rust/target/release/plutosatd [--shots DIR] [--quick] [--url http://127.0.0.1:18083]
//
// Chromium gets a fake microphone (--use-fake-device-for-media-stream: a
// beeping tone). Steps: a user is not offered the view; the admin's view
// connects /ws/nbtx; a dial outside the band disables Arm; tone: Arm shows
// the daemon's summary, Go on air needs the checkbox, the receiver tuned to
// the downlink hears it (its meter rises); SSB: PTT with the microphone (its
// blocks reach the daemon); CW: typed text is keyed; FT8 (not with
// --quick): CQ goes out in the next slot and is logged; RADE is offered;
// OFF; the toolbar's ON AIR; phone layout; no page errors.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18083';
const USER = 'user', ADMIN = 'admin';
const SHOTS = args.shots ?? null;
const QUICK = !!args.quick;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-e2e-nbtx-'));
  const port = new globalThis.URL(URL0).port || '18083';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"',
    '[nbtx]', 'freq_hz = 2400280000', 'atten_db = 20', '',
  ].join('\n'));
  const daemon = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => daemon.kill());
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${URL0}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
}

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok, detail }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
const shot = async (page, name) => { if (SHOTS) await page.screenshot({ path: join(SHOTS, `${name}.png`) }); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 100 }); return true; } catch { return false; }
}
const nbState = (page) => page.evaluate(() => window.plutosat.state.nbtx?.state);
const waitState = (page, s, timeout = 8000) => waitFor(page, (x) => window.plutosat.state.nbtx?.state === x, s, timeout);
const status = (page) => page.evaluate(() => window.plutosat.state.nbtxStatus);

const browser = await chromium.launch({
  headless: true,
  args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'],
});

async function newPage(viewport = { width: 1440, height: 1200 }) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 1, colorScheme: 'dark', permissions: ['microphone'] });
  const page = await ctx.newPage();
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(e.message));
  page.on('console', (m) => {
    const u = m.location()?.url ?? '';
    // the RADE module is optional (npm run wasm:rade); a missing one is reported, not an error here
    if (m.type() === 'error' && !u.endsWith('/api/login') && !/rade/i.test(u + m.text())) page.errors.push(m.text());
  });
  return page;
}

async function login(page, pw) {
  await page.goto(URL0);
  await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  await page.fill('.ps-login input[type=password]', pw);
  await page.click('.ps-login button[type=submit]');
  await waitFor(page, () => !!document.querySelector('.hd-card'));
}

const mode = (page, m) => page.click(`.ps-nbtx-modes button[data-value="${m}"]`);
const waitMode = (page, m) => waitFor(page, (x) => window.plutosat.state.nbtx?.config?.mode === x, m, 5000);

async function armAndGo(page) {
  await waitFor(page, () => !document.querySelector('.ps-nbtx-ctl .ps-tx-arm')?.disabled, null, 8000);
  await page.click('.ps-nbtx-ctl .ps-tx-arm');
  if (!(await waitFor(page, () => !!document.querySelector('dialog.ps-tx-confirm[open]'), null, 10000))) return false;
  await page.check('dialog.ps-tx-confirm[open] .ps-tx-confirm-check');
  await page.click('dialog.ps-tx-confirm[open] .ps-tx-go');
  return waitState(page, 'on_air');
}

const ptt = (page) => page.click('.ps-nbtx-ctl .ps-tx-ptt');

try {
  // ---- a user: no NB TX view
  const u = await newPage();
  await login(u, USER);
  check('a user is not offered NB TX', !(await u.$('.ps-view button[data-value="nbtx"]')));
  await u.context().close();

  // ---- the admin
  const a = await newPage();
  await login(a, ADMIN);
  await a.click('.ps-view button[data-value="nbtx"]');
  check('NB TX view', await waitFor(a, () => !!document.querySelector('.hd-card[data-type="nbtx-control"]') && !!document.querySelector('.hd-card[data-type="nbtx-ft8"]')));
  check('the uplink /ws/nbtx connects', await waitFor(a, () => window.plutosat.state.nbtxLink?.state === 'open', null, 10000));
  check('available in --sim', await a.evaluate(() => window.plutosat.state.nbtx?.available === true));
  check('RADE is offered', !!(await a.$('.ps-nbtx-modes button[data-value="rade"]')));
  // the receiver on the downlink of the dial (2400.280 -> 10489.780 MHz, IF 739.78 MHz); follow RX off
  await a.evaluate(() => window.plutosat.nbtx.setPrefs({ followRx: false }));
  await a.evaluate(() => window.plutosat.nb.set({ freq_hz: 739.78e6, mode: 'usb' }));
  await waitFor(a, () => window.plutosat.state.nbSession?.freq_hz === 739.78e6, null, 8000);

  // ---- out of band: Arm disabled
  await a.fill('.ps-nbtx-freq', '2400.499');
  await a.press('.ps-nbtx-freq', 'Enter');
  await sleep(500);
  check('a dial outside the band is refused', (await a.evaluate(() => window.plutosat.state.nbtx.config.freq_hz)) === 2400280000);
  a.errors = a.errors.filter((e) => !/400 \(Bad Request\)/.test(e));   // that refusal

  // ---- tone
  await mode(a, 'tone');
  check('mode tone', await waitMode(a, 'tone'));
  await a.evaluate(() => {
    window.__meter = -200;
    window.plutosat.store.on('nb.meter', (f) => { window.__meter = Math.max(window.__meter, f.levelDb ?? -200); });
  });
  await a.click('.ps-nbtx-ctl .ps-tx-arm');
  check('Arm shows the daemon\'s summary', await waitFor(a, () => /2400\.280000/.test(document.querySelector('dialog.ps-tx-confirm[open]')?.textContent ?? ''), null, 10000));
  check('Go on air needs the checkbox', await a.evaluate(() => document.querySelector('dialog.ps-tx-confirm[open] .ps-tx-go').disabled));
  await shot(a, 'nbtx-confirm');
  await a.check('dialog.ps-tx-confirm[open] .ps-tx-confirm-check');
  await a.click('dialog.ps-tx-confirm[open] .ps-tx-go');
  check('tone on air', await waitState(a, 'on_air'));
  check('the toolbar shows ON AIR', await waitFor(a, () => document.querySelector('.ps-onair')?.textContent === 'ON AIR' && !document.querySelector('.ps-onair').hidden, null, 3000));
  await sleep(2000);
  const st = await status(a);
  check('the core plays (status)', st?.core?.read > 48000 && st?.pa === 'on', `read ${st?.core?.read}, pa ${st?.pa}, out ${st?.levels?.out_peak_db} dBFS`);
  const meter = await a.evaluate(() => window.__meter);
  check('the receiver hears the tone', meter > -70, `meter max ${meter?.toFixed?.(1)} dBFS`);
  await shot(a, 'nbtx-tone');

  // ---- SSB with the (fake) microphone
  await ptt(a);
  check('PTT releases', await waitState(a, 'armed'));
  await mode(a, 'usb');
  check('mode usb', await waitMode(a, 'usb'));
  await ptt(a);
  check('SSB on air', await waitState(a, 'on_air'));
  check('the microphone starts', await waitFor(a, () => window.plutosat.state.nbtxMic?.state === 'live', null, 8000));
  await sleep(2500);
  const s2 = await status(a);
  check('microphone audio reaches the daemon', (s2?.mic?.stats?.blocks ?? 0) > 50, `blocks ${s2?.mic?.stats?.blocks}, underruns ${s2?.mic?.stats?.underruns}, mic peak ${s2?.levels?.mic_peak_db}`);
  await shot(a, 'nbtx-ssb');

  // ---- CW
  await ptt(a);
  await waitState(a, 'armed');
  await mode(a, 'cw');
  check('mode cw', await waitMode(a, 'cw'));
  await ptt(a);
  check('CW on air', await waitState(a, 'on_air'));
  await a.fill('.ps-nbtx-cwtext', 'test de m0test');
  await a.press('.ps-nbtx-cwtext', 'Enter');
  check('CW keyed', await waitFor(a, () => (window.plutosat.state.nbtxStatus?.cw?.sent ?? '').includes('TEST DE M0TEST'), null, 15000));
  await shot(a, 'nbtx-cw');

  // ---- FT8: CQ in the next slot
  if (!QUICK) {
    await ptt(a);
    await waitState(a, 'armed');
    await a.evaluate(() => { window.plutosat.saveSettings({ myCall: 'M0ABC' }); window.plutosat.nbtx.setPrefs({ myGrid: 'IO91' }); });
    await mode(a, 'ft8');
    check('mode ft8', await waitMode(a, 'ft8'));
    await ptt(a);
    check('FT8 on air (TX enabled per slot)', await waitState(a, 'on_air'));
    await a.click('.hd-card[data-type="nbtx-ft8"] button:text("CQ")');
    check('CQ enabled', await waitFor(a, () => window.plutosat.state.nbtxStatus?.ft8?.enabled && window.plutosat.state.nbtxStatus.ft8.text === 'CQ M0ABC IO91', null, 5000),
      JSON.stringify(await a.evaluate(() => ({ ft8: window.plutosat.state.nbtxStatus?.ft8, qso: window.plutosat.state.nbtxFt8.qso, toast: [...document.querySelectorAll('.ham-toast')].map((t) => t.textContent) }))));
    check('CQ sent in its slot and logged', await waitFor(a, () => window.plutosat.state.nbtxFt8.log.some((e) => e.dir === 'tx' && e.text === 'CQ M0ABC IO91'), null, 20000));
    await shot(a, 'nbtx-ft8');
  }

  // ---- OFF
  await a.click('.ps-nbtx-ctl .ps-tx-off');
  check('OFF', await waitState(a, 'off'));
  check('the DAC is free', await a.evaluate(() => fetch('/api/nbtx').then((r) => r.json()).then((v) => v.dac_owner === null)));

  // ---- phone
  const p = await newPage({ width: 390, height: 844 });
  await login(p, ADMIN);
  await p.click('.ps-view button[data-value="nbtx"]');
  await waitFor(p, () => !!document.querySelector('.hd-card[data-type="nbtx-control"]'));
  const overflow = await p.evaluate(() => document.documentElement.scrollWidth - innerWidth);
  check('phone layout: no horizontal scroll', overflow <= 1, `${overflow} px`);
  await shot(p, 'nbtx-phone');
  check('no page errors', a.errors.length === 0 && p.errors.length === 0, [...a.errors, ...p.errors].slice(0, 3).join(' | '));
} catch (e) {
  check('the run', false, e.stack);
} finally {
  await browser.close();
}
const failed = results.filter((r) => !r.ok);
console.log(`${results.length - failed.length} / ${results.length} passed`);
process.exit(failed.length ? 1 : 0);
