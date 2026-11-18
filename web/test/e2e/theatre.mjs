// Theatre mode of the DATV RX view against plutosatd --sim (RX core 2.0 with
// two signals: both slots run). Build first, then:
//   node test/e2e/theatre.mjs --daemon ../rust/target/release/plutosatd [--ts test-ts/av1_opus.ts] [--shots DIR]
// Checks: entry (button, T), two pictures, the RX switch (select / close /
// reopen, the 0 / 1 keys), sound on the selected picture only, the slot in
// step with the store, the peek line, the sheet (I key, tabs, remembered),
// the tab widgets on the selected slot, the playback buffer, idle fade,
// full screen, one picture when one slot runs, leaving (Esc); phone layout.
import { chromium } from 'playwright-core';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';
import { createServer } from 'node:net';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const SHOTS = args.shots ?? null;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

// a free port (other sessions run daemons on the defaults)
const listener = createServer();
await new Promise((r) => listener.listen(0, '127.0.0.1', r));
const port = listener.address().port;
await new Promise((r) => listener.close(r));
const URL0 = `http://127.0.0.1:${port}`;

const dir = mkdtempSync(join(tmpdir(), 'plutosat-theatre-'));
writeFileSync(join(dir, 'sim.toml'), [
  '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
  '[auth]', 'user_password = "user"', 'admin_password = "admin"',
  '[hardware]', 'mode = "sim"', args.ts ? `sim_ts = "${resolve(args.ts)}"` : '', 'sim_rx_core = "2.0"',
  '[rx0]', 'sym_rate = 333000', 'offset_hz = 0', 'modcod = "auto"', 'auto_start = true',
  '[rx1]', 'sym_rate = 333000', 'offset_hz = 1250000', 'modcod = "auto"', 'auto_start = true', '',
].join('\n'));
const daemon = spawn(resolve(args.daemon ?? '../rust/target/release/plutosatd'), ['-c', join(dir, 'sim.toml'), '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
process.on('exit', () => daemon.kill());
for (let i = 0; i < 100; i++) {
  try { await fetch(`${URL0}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 100)); }
}

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
const shot = async (page, name) => { if (SHOTS) await page.screenshot({ path: join(SHOTS, `${name}.png`) }); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 200 }); return true; } catch { return false; }
}
const login = async (page, pw) => {
  await page.goto(URL0);
  await page.locator('.ps-login input[type=password]').fill(pw);
  await page.locator('.ps-login button[type=submit]').click();
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="datv-video"]'));
};
const playing = (page, n) => waitFor(page, (k) => (window.plutosat.players.get(k)?.stats().video.shown ?? 0) > 10, n, 25000);
// the VideoPanel's mute button of picture n: aria-pressed "true" when muted
const muted = (page, n) => page.evaluate((k) => document.querySelector(`.ps-th-stage .ham-vstage-frame[data-index="${k}"] .ham-video-bar button[aria-pressed]`)?.getAttribute('aria-pressed') === 'true', n);
const shown = (page) => page.evaluate(() => [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].map((f) => !f.hidden));

const browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
let failed = false;
try {
  // ------------------------------------------------------------ desktop (light page theme: the theatre stays dark)
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: 'light' });
  await ctx.addInitScript(() => { try { if (!localStorage.getItem('plutosat-theme')) localStorage.setItem('plutosat-theme', 'light'); } catch { /* */ } });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await login(page, 'admin');
  check('both slots run', await waitFor(page, () => window.plutosat.state.rx0?.running && window.plutosat.state.rx1?.running, null, 10000));
  const av1 = args.ts && await waitFor(page, () => window.plutosat.state.media0?.video?.codec === 'av1', null, 15000);

  await page.getByRole('button', { name: 'Theatre' }).click();
  check('Theatre button opens the theatre', await waitFor(page, () => !!document.querySelector('.ps-theatre'), null, 3000));
  check('dashboard is gone while the theatre shows', await page.evaluate(() => !document.querySelector('.hd-card')));
  const theme = await page.evaluate(() => {
    const th = document.querySelector('.ps-theatre');
    const lum = (c) => { const m = /rgba?\((\d+), (\d+), (\d+)/.exec(c); return m ? (+m[1] + +m[2] + +m[3]) / 3 : -1; };
    return { page: document.documentElement.dataset.theme, th: th.dataset.theme, bg: lum(getComputedStyle(th).backgroundColor),
      fg: lum(getComputedStyle(th).color), surface: getComputedStyle(th).getPropertyValue('--ham-surface').trim() };
  });
  check('always dark (page light)', theme.page === 'light' && theme.th === 'dark' && theme.bg >= 0 && theme.bg < 40 && theme.fg > 150, JSON.stringify(theme));
  check('top bar: brand, conn badge, RX switch, leave', await page.evaluate(() => {
    const t = document.querySelector('.ps-th-top');
    return /DATV RX · theatre/.test(t.textContent) && !!t.querySelector('.ps-conn') && t.querySelectorAll('.ps-th-rx button').length === 2 && /Leave theatre/.test(t.textContent);
  }));
  check('conn badge says Live', await waitFor(page, () => /Live/.test(document.querySelector('.ps-th-top .ps-conn')?.textContent ?? ''), null, 5000));
  check('two pictures when both slots run', JSON.stringify(await shown(page)) === '[true,true]');
  const geo = await page.evaluate(() => [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].map((f) => f.getBoundingClientRect()).map((r) => [r.left, r.top, r.width, r.height]));
  check('pictures side by side, same size', geo.length === 2 && geo[0][1] === geo[1][1] && geo[0][2] === geo[1][2] && geo[1][0] > geo[0][0], JSON.stringify(geo));
  const slot0 = await page.evaluate(() => window.plutosat.state.slot);
  check('selected picture = store slot', await page.evaluate((s) => document.querySelector(`.ham-vstage-frame[data-index="${s}"]`).classList.contains('is-selected'), slot0));
  if (av1) {
    check('RX 0 picture plays', await playing(page, 0));
    // RX 1 receives the simulator's second signal, a synthetic H.264 TS (Playwright's
    // Chromium cannot decode H.264): its picture carries that stream's title
    check('RX 1 picture shows its own stream', await waitFor(page, () => {
      const f = document.querySelector('.ham-vstage-frame[data-index="1"]');
      return window.plutosat.state.media1?.video && /^SIM.*H\.264/.test(f.querySelector('.ham-video-title')?.textContent ?? '');
    }, null, 15000), await page.evaluate(() => {
      const f = document.querySelector('.ham-vstage-frame[data-index="1"]');
      return `${window.plutosat.state.status1?.state} ${window.plutosat.state.media1?.video?.codec_id} title "${f.querySelector('.ham-video-title')?.textContent}" msg "${f.querySelector('.ham-video-msg')?.textContent}"`;
    }));
  }
  await page.evaluate(() => { if (window.plutosat.state.slot !== 0) document.querySelector('.ps-th-rx button[data-slot="0"]').click(); });
  await waitFor(page, () => window.plutosat.state.slot === 0, null, 3000);
  check('sound: RX 0 (selected) unmuted, RX 1 muted', !(await muted(page, 0)) && await muted(page, 1));

  // peek line
  check('peek: Locked, lock steps, MER vs QEF, MODCOD, symbol rate', await waitFor(page, () => {
    const p = document.querySelector('.ps-th-peek');
    const t = p?.textContent ?? '';
    return /Locked/.test(t) && /MER \d/.test(t) && /QEF .* margin [+−]/.test(t) && /QPSK .*\(auto\) · pilots/.test(t) && /kS\/s/.test(t) && !!p.querySelector('.ham-lock-steps');
  }, null, 30000), await page.evaluate(() => document.querySelector('.ps-th-peek')?.textContent));
  await shot(page, 'desktop-two-peek');

  // RX switch: select, close, reopen
  await page.click('.ps-th-rx button[data-slot="1"]');
  check('RX 1 press selects slot 1', await waitFor(page, () => window.plutosat.state.slot === 1 && document.querySelector('.ham-vstage-frame[data-index="1"]').classList.contains('is-selected'), null, 3000));
  check('sound follows the selection', await muted(page, 0) && !(await muted(page, 1)));
  check('peek follows RX 1', await waitFor(page, () => /RX 1/.test(document.querySelector('.ps-th-peek-slot')?.textContent ?? ''), null, 2000));
  await page.click('.ps-th-rx button[data-slot="1"]');
  check('RX 1 pressed again closes it: one picture, RX 0 selected', await waitFor(page, () => window.plutosat.state.slot === 0, null, 3000) && JSON.stringify(await shown(page)) === '[true,false]');
  const b1 = await page.evaluate(() => { const b = document.querySelector('.ps-th-rx button[data-slot="1"]'); return { closed: b.classList.contains('is-closed'), title: b.title }; });
  check('closed picture: button dimmed, tooltip Show RX 1', b1.closed && b1.title === 'Show RX 1', JSON.stringify(b1));
  const one = await page.evaluate(() => document.querySelector('.ham-vstage-frame[data-index="0"]').getBoundingClientRect().width);
  check('one picture is larger', one > geo[0][2] + 50, `${one} vs ${geo[0][2]}`);
  check('RX 0 tooltip when alone', await page.evaluate(() => document.querySelector('.ps-th-rx button[data-slot="0"]').title) === 'RX 0 is shown');
  await page.click('.ps-th-rx button[data-slot="0"]');
  check('the last picture does not close', JSON.stringify(await shown(page)) === '[true,false]');
  await shot(page, 'desktop-one');
  await page.keyboard.press('1');
  check('key 1 reopens and selects RX 1', await waitFor(page, () => window.plutosat.state.slot === 1, null, 3000) && JSON.stringify(await shown(page)) === '[true,true]');
  await page.keyboard.press('0');
  check('key 0 selects RX 0', await waitFor(page, () => window.plutosat.state.slot === 0, null, 3000));
  // click on a picture selects it
  await page.click('.ham-vstage-frame[data-index="1"] .ham-video-stage', { position: { x: 40, y: 40 } });
  check('click on a picture selects its slot', await waitFor(page, () => window.plutosat.state.slot === 1, null, 3000));
  await page.keyboard.press('0');
  await waitFor(page, () => window.plutosat.state.slot === 0, null, 3000);

  // the sheet: I cycles hidden / peek / open, tabs, widgets on the selected slot
  const snap = () => page.evaluate(() => document.querySelector('.ps-th-sheet').dataset.snap);
  const s0 = await snap();
  await page.keyboard.press('i');
  const s1 = await snap();
  check('I cycles the sheet', s0 === 'peek' && s1 === 'open', `${s0} → ${s1}`);
  check('Receiver tab: status with counters + MER history, constellation', await waitFor(page, () => {
    const p = document.querySelector('#ps-th-tab-receiver');
    return !p.hidden && !!p.querySelector('[data-type="datv-status"] .ps-trend') && /LLR queue/.test(p.textContent) && !!p.querySelector('[data-type="datv-constellation"] canvas');
  }, null, 5000));
  await sleep(500);                      // the sheet's height transition
  const pics = await page.evaluate(() => document.querySelector('.ham-vstage-frame[data-index="0"]').getBoundingClientRect().height);
  check('pictures shrink above the open sheet (not covered)', pics < geo[0][3] && await page.evaluate(() =>
    document.querySelector('.ps-th-stage').getBoundingClientRect().bottom <= document.querySelector('.ps-th-sheet').getBoundingClientRect().top + 1));
  await sleep(1500);
  await shot(page, 'desktop-sheet-receiver');
  await page.keyboard.press('1');
  check('tab widgets follow the slot', await waitFor(page, () => /Slot 1 lock|slot 1/.test(document.querySelector('#ps-th-tab-receiver [data-type="datv-status"]')?.textContent + document.querySelector('#ps-th-tab-receiver .ps-th-wstatus')?.textContent), null, 5000));
  await page.keyboard.press('0');
  await page.click('.ps-th-tabs [data-tab="settings"]');
  check('Receiver settings tab: datv-control and the playback buffer', await waitFor(page, () => {
    const p = document.querySelector('#ps-th-tab-settings');
    return !p.hidden && !!p.querySelector('[data-type="datv-control"] form') && !!p.querySelector('.ps-th-buffer select');
  }, null, 3000));
  await page.selectOption('.ps-th-buffer select', 'custom');
  await page.fill('.ps-th-buffer input', '400');
  await page.press('.ps-th-buffer input', 'Tab');
  check('custom playback buffer reaches the players', await waitFor(page, () => [0, 1].every((n) => {
    const b = window.plutosat.players.get(n)?.stats().buffer; return b?.mode === 'custom' && Math.round(b.targetMs) === 400;
  }), null, 3000));
  await shot(page, 'desktop-sheet-settings');
  await page.click('.ps-th-tabs [data-tab="playback"]');
  check('Playback tab: the VideoPanel stats rows', await waitFor(page, () => /Arrival jitter/.test(document.querySelector('#ps-th-tab-playback')?.textContent ?? '') && /Audio buffer/.test(document.querySelector('#ps-th-tab-playback').textContent), null, 3000));
  await page.click('.ps-th-tabs [data-tab="events"]');
  check('Events tab', await waitFor(page, () => !!document.querySelector('#ps-th-tab-events .ps-events'), null, 3000));
  await page.click('.ps-th-tabs [data-tab="spectrum"]');
  check('Spectrum tab: the wideband panadapter', await waitFor(page, () => !!document.querySelector('#ps-th-tab-spectrum .ps-pan canvas'), null, 3000));
  await sleep(1500);
  await shot(page, 'desktop-sheet-spectrum');
  const prefs = await page.evaluate(() => JSON.parse(localStorage.getItem('plutosat-theatre')));
  check('sheet position and tab remembered', prefs?.snap === 'open' && prefs?.tab === 'spectrum', JSON.stringify(prefs));

  // idle: the top bar and the titles fade after 3 s without pointer movement
  await page.mouse.move(700, 300);
  check('top bar shown after movement', await page.evaluate(() => !document.querySelector('.ps-theatre').classList.contains('is-idle')));
  await sleep(3600);
  const idle = await page.evaluate(() => ({ idle: document.querySelector('.ps-theatre').classList.contains('is-idle'), op: getComputedStyle(document.querySelector('.ps-th-top')).opacity }));
  check('top bar fades after 3 s', idle.idle && +idle.op < 0.05, JSON.stringify(idle));
  await shot(page, 'desktop-idle');
  await page.mouse.move(720, 320);
  check('movement brings it back', await waitFor(page, () => !document.querySelector('.ps-theatre').classList.contains('is-idle'), null, 1000));

  // full screen (F)
  await page.keyboard.press('f');
  const fs = await waitFor(page, () => document.fullscreenElement === document.querySelector('.ps-theatre'), null, 2000);
  check('F: full screen', fs);
  if (fs) { await page.keyboard.press('f'); await waitFor(page, () => !document.fullscreenElement, null, 2000); }

  // one slot stops: one picture
  await page.evaluate(() => fetch('/api/rx/1/stop', { method: 'POST' }));
  check('RX 1 stopped: one picture', await waitFor(page, () => !window.plutosat.state.rx1?.running && [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].filter((f) => !f.hidden).length === 1, null, 5000));
  check('stopped slot button tooltip', await page.evaluate(() => document.querySelector('.ps-th-rx button[data-slot="1"]').title) === 'Show RX 1 (stopped)');
  await page.evaluate(() => fetch('/api/rx/1/start', { method: 'POST' }));
  check('RX 1 started again: two pictures', await waitFor(page, () => [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].filter((f) => !f.hidden).length === 2, null, 5000));

  // Esc leaves; T enters with the remembered sheet
  await page.keyboard.press('Escape');
  check('Esc leaves: dashboard back with the conn badge', await waitFor(page, () => !document.querySelector('.ps-theatre') && !!document.querySelector('.hd-card[data-type="datv-video"]') && !!document.querySelector('.hd-toolbar .ps-conn'), null, 3000));
  await page.keyboard.press('t');
  check('T enters; the sheet opens on the remembered tab', await waitFor(page, () => document.querySelector('.ps-th-sheet')?.dataset.snap === 'open' && !document.querySelector('#ps-th-tab-spectrum').hidden, null, 3000));
  await page.keyboard.press('i');
  check('I: hidden (the pictures get the room)', await snap() === 'hidden');
  await sleep(500);
  await shot(page, 'desktop-sheet-hidden');
  await page.keyboard.press('i');
  await page.getByRole('button', { name: /Leave theatre/ }).click();
  check('Leave theatre button', await waitFor(page, () => !document.querySelector('.ps-theatre'), null, 2000));
  check('no page errors', errors.length === 0, errors.join(' | '));
  await ctx.close();

  // ------------------------------------------------------------ phone
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true, colorScheme: 'dark' });
  const p2 = await phone.newPage();
  const perr = [];
  p2.on('pageerror', (e) => perr.push(e.message));
  await login(p2, 'user');
  await p2.getByRole('button', { name: 'Theatre' }).tap();
  check('phone: theatre opens', await waitFor(p2, () => !!document.querySelector('.ps-theatre'), null, 3000));
  const pg = await p2.evaluate(() => [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].filter((f) => !f.hidden).map((f) => f.getBoundingClientRect()).map((r) => [r.left, r.top, r.width, r.height]));
  check('phone: two pictures stacked', pg.length === 2 && pg[1][1] > pg[0][1] && pg[0][0] === pg[1][0], JSON.stringify(pg));
  check('phone: no horizontal scroll', await p2.evaluate(() => document.querySelector('.ps-theatre').scrollWidth <= innerWidth + 1 && document.querySelector('.ps-th-top').scrollWidth <= innerWidth + 1));
  if (av1) await playing(p2, 0);
  await sleep(1500);
  await shot(p2, 'phone-peek');
  await p2.tap('.ps-th-sheet .ham-sheet-handle');
  check('phone: handle tap opens the sheet', await waitFor(p2, () => document.querySelector('.ps-th-sheet').dataset.snap === 'open', null, 2000));
  await p2.tap('.ps-th-tabs [data-tab="receiver"]');
  await sleep(1500);
  await shot(p2, 'phone-open-receiver');
  // drag the handle down to hidden
  const h = await p2.locator('.ps-th-sheet .ham-sheet-handle').boundingBox();
  await p2.evaluate(({ x, y }) => {
    const hd = document.querySelector('.ps-th-sheet .ham-sheet-handle');
    const ev = (type, yy) => hd.dispatchEvent(new PointerEvent(type, { pointerId: 7, pointerType: 'touch', clientX: x, clientY: yy, bubbles: true, isPrimary: true }));
    ev('pointerdown', y); for (let k = 1; k <= 10; k++) ev('pointermove', y + k * 70); ev('pointerup', y + 700);
  }, { x: h.x + h.width / 2, y: h.y + h.height / 2 });
  check('phone: dragging the handle down hides the sheet', await waitFor(p2, () => document.querySelector('.ps-th-sheet').dataset.snap === 'hidden', null, 2000),
    await p2.evaluate(() => document.querySelector('.ps-th-sheet').dataset.snap));
  await sleep(600);
  await shot(p2, 'phone-hidden');
  await p2.tap('.ps-th-rx button[data-slot="0"]');   // RX 0 selected: closes it, RX 1 alone
  check('phone: RX switch closes the selected picture', await waitFor(p2, () => window.plutosat.state.slot === 1
    && [...document.querySelectorAll('.ps-th-stage .ham-vstage-frame')].filter((f) => !f.hidden).length === 1, null, 3000));
  await sleep(800);
  await shot(p2, 'phone-one');
  check('phone: no page errors', perr.length === 0, perr.join(' | '));
  await phone.close();
} catch (err) {
  console.error(err);
  failed = true;
} finally {
  await browser.close();
  daemon.kill();
}
const bad = results.filter((r) => !r.ok);
console.log(`${results.length - bad.length}/${results.length} checks passed`);
process.exit(failed || bad.length ? 1 : 0);
