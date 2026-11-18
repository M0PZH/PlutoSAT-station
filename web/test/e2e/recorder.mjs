// End-to-end check of the Recordings card (the station's background
// recorder, api.md 6.6) in headless Chromium (playwright-core) against
// plutosatd --sim with a simulated RADE station (hardware.sim_rade_speech:
// rade_c's speech sample, an over every 14 s) and the recorder's RADE
// channel enabled: the card shows the channel, an over appears, is decoded,
// and its speech and received audio load in the player; as admin the
// settings save.
//
//   npm run build
//   node test/e2e/recorder.mjs --daemon ../rust/target/release/plutosatd [--shots DIR]
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18097';
const SHOTS = args.shots ?? null;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });
const speech = resolve(import.meta.dirname, '../../../rust/crates/plutosat-rade/third_party/rade_c/wav/brian_g8sez.wav');

let daemon = null, dir = null;
if (args.daemon) {
  dir = mkdtempSync(join(tmpdir(), 'plutosat-rec-e2e-'));
  const port = new globalThis.URL(URL0).port || '18097';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', 'admin_password = "admin"',
    '[hardware]', 'mode = "sim"', `sim_rade_speech = "${speech}"`, 'sim_rade_period_s = 14.0',
    '[recorder]', `dir = "${join(dir, 'rec')}"`,
    '[[recorder.channels]]', 'id = "rade"', 'enabled = true', 'mode = "rade"', '',
  ].join('\n'));
  daemon = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => { daemon.kill(); rmSync(dir, { recursive: true, force: true }); });
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${URL0}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
}

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 250 }); return true; } catch { return false; }
}

const browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
try {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 1100 }, colorScheme: 'dark' });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  await page.goto(URL0);
  await waitFor(page, () => window.plutosat?.state.conn.state === 'open');
  await page.click('.ps-view button:has-text("Narrowband")');
  const card = '.hd-card[data-type="nb-recorder"]';
  check('the Recordings card is in the Narrowband view', await waitFor(page, (c) => !!document.querySelector(c), card));
  check('it shows the RADE channel running', await waitFor(page, (c) => /rade · RADE 10489\.6400 · (listening|in sync)/.test(document.querySelector(c)?.textContent ?? ''), card),
    await page.evaluate((c) => document.querySelector(`${c} .ps-rec-chans`)?.textContent, card));
  check('an over is recorded and decoded (within 40 s)', await waitFor(page, () => (window.plutosat.state.recOvers ?? []).some((o) => o.post?.state === 'done'), null, 40000),
    await page.evaluate(() => JSON.stringify((window.plutosat.state.recOvers ?? []).map((o) => [o.id, o.state, o.post?.state]))));
  const row = `${card} .ps-rec-table tbody tr:has(td:has-text("decoded"))`;
  await page.click(row);
  check('the player opens with the speech', await waitFor(page, (c) => /speech\.wav$/.test(document.querySelector(`${c} audio`)?.src ?? ''), card));
  const dur = await page.evaluate(async (c) => {
    const a = document.querySelector(`${c} audio`);
    a.preload = 'auto'; a.load();
    await new Promise((r) => { a.onloadedmetadata = r; a.onerror = r; setTimeout(r, 5000); });
    return a.duration;
  }, card);
  check('the decoded speech loads (about 10 s)', dur > 8 && dur < 14, `${dur} s`);
  await page.click(`${card} button:has-text("Received audio")`);
  const dur2 = await page.evaluate(async (c) => {
    const a = document.querySelector(`${c} audio`);
    a.preload = 'auto'; a.load();
    await new Promise((r) => { a.onloadedmetadata = r; a.onerror = r; setTimeout(r, 5000); });
    return a.src.endsWith('audio.wav') ? a.duration : -1;
  }, card);
  check('the received audio loads (the over with pre- and post-roll)', dur2 > 9 && dur2 < 16, `${dur2} s`);
  check('no settings for users', await page.evaluate((c) => document.querySelector(`${c} .ps-rec-settings`).hidden, card));
  if (SHOTS) await page.locator(card).screenshot({ path: join(SHOTS, 'recorder-user.png') });

  // admin: the settings
  await page.evaluate(() => fetch('/api/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: 'admin' }) }));
  await page.reload();
  await waitFor(page, () => window.plutosat?.state.conn.state === 'open' && window.plutosat.state.role === 'admin');
  check('admin: the settings', await waitFor(page, (c) => !document.querySelector(`${c} .ps-rec-settings`)?.hidden, card));
  await page.click(`${card} .ps-rec-settings summary`);
  await page.fill(`${card} .ps-rec-store input[aria-label="Storage limit, MB"]`, '1500');
  await page.click(`${card} .ps-rec-store button:has-text("Save")`);
  check('admin: saved', await waitFor(page, () => window.plutosat.state.recStatus?.config?.max_mb === 1500));
  const st = await (await page.evaluate(() => fetch('/api/recorder').then((r) => r.json())));
  check('the channel still records after saving', st.channels?.[0]?.enabled === true && st.channels?.[0]?.id === 'rade', JSON.stringify(st.channels?.[0]?.state));
  if (SHOTS) {
    await page.click(`${card} .ps-rec-table tbody tr`);
    await page.locator(card).screenshot({ path: join(SHOTS, 'recorder-admin.png') });
  }
  check('no page errors', errors.length === 0, errors.join(' | '));
} finally {
  await browser.close();
}
const failed = results.filter((r) => !r.ok).length;
console.log(`${results.length - failed}/${results.length} checks passed`);
process.exit(failed ? 1 : 0);
