// End-to-end check of the DATV TX view in headless Chromium (playwright-core)
// against plutosatd --sim, whose simulated TX core consumes the DMA at the
// symbol rate and loops the signal into the simulated receiver (api.md 7.6).
//
//   npm run build
//   node test/e2e/tx.mjs --daemon ../rust/target/debug/plutosatd --shots DIR [--rates 1000000,333000,125000,33000]
//   node test/e2e/tx.mjs --url http://127.0.0.1:18080 --shots DIR     (a running daemon: passwords user / admin,
//                                                                       [tx] arm_timeout_s = 15 for the arm-timeout step)
//
// Chromium gets a fake camera and microphone (--use-fake-device-for-media-stream).
// Headless Chromium encodes AV1 and Opus only (no H.264 / H.265 / AAC
// encoders): the page falls back to them by itself.
//
// Steps: a user sees no TX view and may not configure; the admin's TX view
// connects /ws/tx and probes the encoders; the settings form rejects a
// signal outside the band and applies a new symbol rate (the plan follows);
// Arm shows the daemon's summary, Go on air needs the checkbox, Cancel
// switches off; on air: frames, the uplink, no drops, the tx0 preview plays
// and the clock code is read back (glass -> screen), rx0 tuned to the TX
// locks and plays (glass -> downlink); PTT toggle and hold (release and on
// air again with the same confirmation); the watchdogs: heartbeat stopped,
// the REST emergency off from another admin (who sees ON AIR in the
// toolbar, as a user does), take-over, the page hidden, the page closed,
// the arm timeout, the time limit; phone layout. With --rates the latency
// is measured at each symbol rate.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18081';
const USER = args.user ?? 'user', ADMIN = args.admin ?? 'admin';
const SHOTS = args.shots ?? null;
const RATES = args.rates ? String(args.rates).split(',').map(Number) : [];
const QUICK = !!args.quick;          // skip the slow watchdog steps (arm timeout, time limit)
const LATENCY_ONLY = !!args['latency-only'];   // only the --rates measurement (e.g. against the board: --url, --path loopback)
const RX_PATH = args.path ?? 'auto';           // the preview's rx0 path for "Tune rx0 to TX" (auto, loopback, cable, qo100)
const MEASURE_S = +(args['measure-s'] ?? 0);   // extra seconds on air per rate (more samples)
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

let daemon = null;
if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-e2e-tx-'));
  const port = new globalThis.URL(URL0).port || '18081';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"',
    '[rx0]', 'sym_rate = 333000', 'offset_hz = 0', 'modcod = "auto"', 'auto_start = true',
    '[tx]', 'callsign = "M0TEST"', 'arm_timeout_s = 15', '',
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 100 }); return true; } catch { return false; }
}
const txState = (page) => page.evaluate(() => window.plutosat.state.tx0?.state);
const waitState = (page, s, timeout = 8000) => waitFor(page, (x) => window.plutosat.state.tx0?.state === x, s, timeout);
const alarm = (page) => page.evaluate(() => window.plutosat.state.txAlarm?.reason ?? null);

const browser = await chromium.launch({
  headless: true,
  args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'],
});

async function newPage(viewport = { width: 1440, height: 1100 }, extra = {}) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 1, colorScheme: 'dark', permissions: ['camera', 'microphone'], ...extra });
  const page = await ctx.newPage();
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error' && !(m.location()?.url ?? '').endsWith('/api/login')) page.errors.push(m.text()); });
  return page;
}

async function login(page, pw) {
  await page.goto(URL0);
  await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  await page.fill('.ps-login input[type=password]', pw);
  await page.click('.ps-login button[type=submit]');
  await waitFor(page, () => !!document.querySelector('.hd-card'));
}

async function openTx(page) {
  await page.click('.ps-view button[data-value="tx"]');
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="tx-control"]'));
  return waitFor(page, () => window.plutosat.state.txLink?.state === 'open' && !!window.plutosat.state.txEncoders, null, 10000);
}

async function arm(page) {
  await waitFor(page, () => !document.querySelector('.ps-tx-arm')?.disabled, null, 8000);
  await page.click('.ps-tx-arm');
  return waitFor(page, () => !!document.querySelector('dialog.ps-tx-confirm[open]'), null, 10000);
}

async function goOnAir(page) {
  if (!(await arm(page))) return false;
  await page.check('.ps-tx-confirm-check');
  await page.click('.ps-tx-go');
  return waitState(page, 'on_air');
}

const offRest = (page) => page.evaluate(() => fetch('/api/tx/0/off', { method: 'POST' }).then((r) => r.status));

async function measureRates(a) {
  const table = [];
  await a.selectOption('select[name=rxpath]', RX_PATH);
  for (const sr of RATES) {
    await a.evaluate((x) => window.plutosat.tx.configure({ sym_rate: x }), sr);
    await waitFor(a, (x) => window.plutosat.state.tx0?.config?.sym_rate === x, sr, 5000);
    await a.click('.hd-card[data-type="tx-preview"] button:has-text("Tune rx0 to TX")');
    await goOnAir(a);
    const n = sr < 100000 ? 12 : 30;
    await waitFor(a, (k) => (window.plutosat.state.txLatency?.downlink?.count ?? 0) >= k, n, 90000);
    if (MEASURE_S) await sleep(MEASURE_S * 1000);
    const rx = await a.evaluate(() => ({ lat: window.plutosat.state.txLatency.downlink, mer: window.plutosat.state.status0?.mer_db, locked: window.plutosat.state.status0?.locked }));
    await a.click('.hd-card[data-type="tx-preview"] .ham-seg button[data-value="tx0"]');
    await waitFor(a, (k) => (window.plutosat.state.txLatency?.preview?.count ?? 0) >= k, n, 60000);
    if (MEASURE_S) await sleep(MEASURE_S * 500);
    const r = await a.evaluate(() => ({ lat: window.plutosat.state.txLatency, st: window.plutosat.state.txStatus, loc: window.plutosat.state.txLocal }));
    const row = { sym_rate: sr, preview: r.lat.preview, downlink: rx.lat, rx_locked: rx.locked, mer_db: rx.mer, daemon_to_air_ms: r.st.latency?.daemon_to_air_ms, encode_ms: +r.loc.enc.encodeMs?.toFixed(1),
      estimate_ms: Math.round(r.loc.glassToAir ?? 0), rtt_ms: r.loc.rtt != null ? +r.loc.rtt.toFixed(1) : null, video: `${r.loc.enc.video.width}x${r.loc.enc.video.height}`, video_bps: r.loc.enc.video.bitrate,
      skip: r.loc.enc.video.skip, dropped: r.st.uplink.video_dropped, late_aus: r.st.mux.late_aus, frames: r.st.frames, cpu_pct: r.st.cpu_pct };
    table.push(row);
    console.log(`latency ${sr}: ${JSON.stringify(row)}`);
    await a.click('.ps-tx-off');
    await waitState(a, 'off');
    await a.click('.hd-card[data-type="tx-preview"] .ham-seg button[data-value="rx0"]').catch(() => {});
  }
  check('latency measured at every rate', table.every((r) => r.preview?.count && r.downlink?.count), table.map((r) => r.sym_rate).join(','));
  if (SHOTS) writeFileSync(join(SHOTS, `latency${args.label ? `-${args.label}` : ''}.json`), JSON.stringify(table, null, 1));
  return table;
}

try {
  if (LATENCY_ONLY) {
    const a = await newPage();
    await login(a, ADMIN);
    check('admin: TX view', await openTx(a));
    await measureRates(a);
    await offRest(a);
    throw Object.assign(new Error('done'), { done: true });
  }
  // ------------------------------------------------------------ a user: no TX
  const u = await newPage();
  await login(u, USER);
  check('user: no DATV TX view', !(await u.$('.ps-view button[data-value="tx"]')));
  const put = await u.evaluate(() => fetch('/api/tx/0/config', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: '{"atten_db": 40}' }).then((r) => r.status));
  check('user: PUT /api/tx/0/config refused', put === 403, `${put}`);
  check('user: TX state readable', await waitFor(u, () => window.plutosat.state.tx0?.state === 'off'));

  // ------------------------------------------------------------ admin: the view
  const a = await newPage();
  await login(a, ADMIN);
  check('admin: TX view, uplink connected, encoders probed', await openTx(a));
  const enc = await a.evaluate(() => window.plutosat.state.txEncoders);
  console.log('encoders:', JSON.stringify(enc));
  const prefs = await a.evaluate(() => window.plutosat.state.txPrefs);
  check('codecs fall back to what the browser encodes', enc[prefs.vcodec] === true && enc[prefs.acodec] === true, `${prefs.vcodec} + ${prefs.acodec}`);
  const disabledCodecs = await a.$$eval('select[name=vcodec] option', (os) => os.filter((o) => o.disabled).map((o) => o.value));
  check('codecs the browser lacks are disabled', disabledCodecs.every((c) => enc[c] === false) && disabledCodecs.length === Object.entries(enc).filter(([k, v]) => ['h264', 'h265', 'av1'].includes(k) && !v).length, disabledCodecs.join(','));
  await shot(a, 'desktop-tx-off');

  // settings: a signal outside the band is refused, a new symbol rate applies and the plan follows
  const form = '.hd-card[data-type="tx-settings"]';
  await a.fill(`${form} input[name=freq]`, '2401.6');
  check('settings: outside the band -> Apply disabled, error shown', await waitFor(a, (f) => document.querySelector(`${f} button[type=submit]`).disabled
    && /outside the band/.test(document.querySelector(`${f} [role=alert]`).textContent), form, 3000));
  await a.click(`${form} button:has-text("Revert")`);
  await a.selectOption(`${form} select[name=sym_rate]`, '250000');
  check('settings: the plan of the edited values', await waitFor(a, (f) => /video 2[0-9]{2} kbit\/s/.test(document.querySelector(`${f} .ps-tx-planline`).textContent), form, 4000),
    await a.$eval(`${form} .ps-tx-planline`, (e) => e.textContent));
  await a.click(`${form} button[type=submit]`);
  check('settings: 250 kS/s applied, plan 250000', await waitFor(a, () => window.plutosat.state.tx0?.config?.sym_rate === 250000 && Math.round(window.plutosat.state.tx0?.plan?.sym_rate) === 250000, null, 5000));
  await a.selectOption(`${form} select[name=sym_rate]`, '333000');
  await a.click(`${form} button[type=submit]`);
  await waitFor(a, () => window.plutosat.state.tx0?.config?.sym_rate === 333000, null, 5000);

  // 8PSK and short frames (TX core 1.2, protocol 1.14): offered, the plan follows, 9/10 has no short code
  await a.selectOption(`${form} select[name=modcod]`, '8psk2/3');
  await a.check(`${form} input[name=short]`);
  check('settings: 8PSK 2/3 short, the plan of the edited values', await waitFor(a, (f) => /video \d+ kbit\/s/.test(document.querySelector(`${f} .ps-tx-planline`).textContent), form, 4000),
    await a.$eval(`${form} .ps-tx-planline`, (e) => e.textContent));
  await a.click(`${form} button[type=submit]`);
  check('settings: 8psk2/3 short applied, PLFRAME 5490 symbols', await waitFor(a, () => {
    const t = window.plutosat.state.tx0;
    return t?.config?.modcod === '8psk2/3' && t?.config?.short === true && t?.plan?.short === true && Math.abs(t.plan.frame_ms - 5490 / 333.333333) < 0.01;
  }, null, 5000), await a.evaluate(() => JSON.stringify({ c: window.plutosat.state.tx0?.config?.modcod, p: window.plutosat.state.tx0?.plan?.frame_ms })));
  await a.selectOption(`${form} select[name=modcod]`, '8psk9/10');
  check('settings: 9/10 -> the short switch off', await a.evaluate((f) => { const x = document.querySelector(`${f} input[name=short]`); return x.disabled && !x.checked; }, form));
  await a.selectOption(`${form} select[name=modcod]`, 'qpsk2/3');
  await a.click(`${form} button[type=submit]`);
  check('settings: back to qpsk2/3 normal frames', await waitFor(a, () => window.plutosat.state.tx0?.config?.modcod === 'qpsk2/3' && window.plutosat.state.tx0?.config?.short === false, null, 5000));

  // arm: the daemon's summary; Go on air needs the checkbox; Cancel switches off
  check('arm: confirmation dialog', await arm(a));
  const text = await a.$eval('dialog.ps-tx-confirm', (d) => d.textContent);
  const want = ['2405.5000 MHz', '10495.0000 MHz', '2404.5000 MHz', '333.33 kS/s', 'QPSK 2/3', '30 dB', '2401.500 .. 2409.500 MHz', 'M0TEST'];
  check('arm: summary shows frequency, LO, symbol rate, MODCOD, attenuation, band, callsign', want.every((w) => text.includes(w)), want.filter((w) => !text.includes(w)).join(', '));
  check('arm: armed, the attenuation at idle', await waitFor(a, () => window.plutosat.state.txStatus?.state === 'armed' && window.plutosat.state.txStatus?.atten_db > 80, null, 4000));
  check('arm: the band comes with the tx.armed summary (1.4)', await a.evaluate(() => window.plutosat.state.txArm?.summary?.band_min_hz === 2401.5e6 && window.plutosat.state.txArm?.summary?.band_max_hz === 2409.5e6));
  check('arm: the daemon counts the arm timeout down (tx.status arm_expires_in_s)', await waitFor(a, () => { const s = window.plutosat.state.txStatus; return s?.state === 'armed' && s.arm_expires_in_s > 0 && s.arm_expires_in_s <= 15; }, null, 4000));
  {
    const { shown, daemon } = await a.evaluate(() => ({ shown: document.querySelector('.ps-tx-expiry')?.textContent ?? '', daemon: window.plutosat.state.txStatus?.arm_expires_in_s }));
    const n = +(/off in (\d+) s/.exec(shown)?.[1] ?? NaN);
    check('arm: the dialog shows the daemon\'s countdown', Math.abs(n - Math.ceil(daemon)) <= 1, `${shown} / ${daemon}`);
  }
  check('arm: Go on air disabled until confirmed', await a.$eval('.ps-tx-go', (b) => b.disabled));
  check('toolbar: TX ARMED', await a.$eval('.ps-onair', (e) => !e.hidden && /ARMED/.test(e.textContent)));
  await shot(a, 'desktop-tx-confirm');
  await a.click('dialog.ps-tx-confirm button:has-text("Cancel")');
  check('arm: Cancel -> off', await waitState(a, 'off'));

  // on air
  check('on air after the confirmation', await goOnAir(a));
  check('toolbar: ON AIR', await a.$eval('.ps-onair', (e) => !e.hidden && e.textContent === 'ON AIR'));
  check('on air: data PLFRAMEs', await waitFor(a, () => (window.plutosat.state.txStatus?.frames?.data ?? 0) > 20, null, 10000));
  check('on air: the uplink takes video and audio', await waitFor(a, () => { const u = window.plutosat.state.txStatus?.uplink; return u && u.video_accepted > 20 && u.audio_in > 20; }, null, 10000));
  check('preview (tx0): video plays', await waitFor(a, () => (window.plutosat.state.txLatency?.preview?.count ?? 0) > 30, null, 15000));
  const s1 = await a.evaluate(() => ({ st: window.plutosat.state.txStatus, loc: window.plutosat.state.txLocal, lat: window.plutosat.state.txLatency }));
  check('on air: a key frame was requested (tx.keyframe)', s1.loc.enc.counters.keyRequests >= 1 && s1.loc.enc.counters.keyFrames >= 1, `${s1.loc.enc.counters.keyRequests} requests, ${s1.loc.enc.counters.keyFrames} key frames`);
  check('on air: the key-frame buffer and the output in tx.status (1.9: auto, measuring the uplink; no dBm without a calibration)',
    s1.st.keyframe?.mode === 'auto' && s1.st.keyframe?.ms > 0 && s1.st.keyframe?.measured?.key_frames >= 1
      && s1.st.power?.level_dbfs < 0 && s1.st.power?.calibrated === false && s1.st.power?.dbm === null,
    JSON.stringify({ keyframe: s1.st.keyframe, power: s1.st.power }));
  check('on air: nothing dropped', s1.st.uplink.video_dropped === 0 && s1.st.uplink.audio_dropped === 0 && s1.st.uplink.bad === 0 && s1.loc.sent.sendDrops === 0,
    `video ${s1.st.uplink.video_dropped} audio ${s1.st.uplink.audio_dropped} bad ${s1.st.uplink.bad}`);
  check('on air: video near the target', s1.st.rates.video_bps > 0.5 * s1.st.rates.target_video_bps && s1.st.rates.video_bps < 1.2 * s1.st.rates.target_video_bps,
    `${s1.st.rates.video_bps} of ${s1.st.rates.target_video_bps}`);
  const pl = s1.lat.preview;
  check('glass -> preview latency read from the clock code', pl && pl.median > 20 && pl.median < 3000 && pl.misses < pl.count, JSON.stringify(pl));
  await sleep(1000);
  await shot(a, 'desktop-tx-onair');

  // rx0 tuned to the transmission (the sim loops TX into RX; it reports the loopback as "digital")
  if (args.path) {
    // a board (--url): the given path, e.g. cable for TX1 cabled to RX1 with the RX LO at the uplink
    await a.selectOption('select[name=rxpath]', RX_PATH);
  } else {
    check('preview: Auto follows the reported loopback', await waitFor(a, () => window.plutosat.state.txStatus?.loopback === 'digital'
      && document.querySelector('select[name=rxpath] option[value=auto]')?.textContent === 'Auto (loopback)', null, 4000));
  }
  await a.click('.hd-card[data-type="tx-preview"] button:has-text("Tune rx0 to TX")');
  check('rx0 tuned to TX locks', await waitFor(a, () => window.plutosat.state.status0?.locked === true && window.plutosat.state.rx0?.config?.offset_hz === window.plutosat.state.tx0?.config?.offset_hz, null, 20000));
  check('downlink (rx0): video plays, clock read', await waitFor(a, () => (window.plutosat.state.txLatency?.downlink?.count ?? 0) > 20, null, 20000));
  const s2 = await a.evaluate(() => ({ lat: window.plutosat.state.txLatency, st: window.plutosat.state.txStatus, loc: window.plutosat.state.txLocal, svc: window.plutosat.state.media0?.service?.name }));
  check('downlink: the own service', s2.svc === 'M0TEST', s2.svc);
  console.log(`latency at 333 kS/s: glass->preview ${JSON.stringify(s2.lat.preview)} glass->downlink ${JSON.stringify(s2.lat.downlink)} daemon_to_air ${s2.st.latency?.daemon_to_air_ms} ms, encode ${s2.loc.enc.encodeMs?.toFixed(1)} ms, estimate ${s2.loc.glassToAir?.toFixed(0)} ms`);
  await sleep(1000);
  await shot(a, 'desktop-tx-downlink');
  await a.click('.hd-card[data-type="tx-preview"] .ham-seg button[data-value="tx0"]');

  // PTT toggle: release and on air again (the same confirmation)
  await a.click('.ps-tx-ptt');
  check('PTT toggle: release -> armed', await waitState(a, 'armed'));
  await sleep(500);
  await a.click('.ps-tx-ptt');
  check('PTT toggle: on air again without a new confirmation', await waitState(a, 'on_air'));
  // PTT hold
  await a.click('.hd-card[data-type="tx-control"] .ham-seg button[data-value="hold"]');
  await a.click('.ps-tx-ptt');                        // in hold mode a click is press + release: back to armed
  await waitState(a, 'armed');
  const box = await a.locator('.ps-tx-ptt').boundingBox();
  await a.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await a.mouse.down();
  check('PTT hold: pressed -> on air', await waitState(a, 'on_air'));
  await sleep(800);
  await a.mouse.up();
  check('PTT hold: let go -> armed', await waitState(a, 'armed'));
  await a.click('.ps-tx-off');
  check('Off', await waitState(a, 'off'));
  check('Off: no alarm (an ordinary off)', (await alarm(a)) === null);
  await a.click('.hd-card[data-type="tx-control"] .ham-seg button[data-value="toggle"]');

  // watchdog: the heartbeat stops (a frozen page)
  await goOnAir(a);
  await a.evaluate(() => window.plutosat.tx.link.stopHeartbeat());
  const t0 = Date.now();
  check('watchdog: no heartbeat -> off', await waitState(a, 'off', 8000), `${Date.now() - t0} ms`);
  check('watchdog: shown as heartbeat', (await alarm(a)) === 'heartbeat' && await a.$eval('.ps-tx-alarm', (e) => !e.hidden && /heartbeat/.test(e.textContent)));
  await shot(a, 'desktop-tx-watchdog');

  // emergency off from another admin (REST), who sees ON AIR in the toolbar like any user
  const b = await newPage({ width: 1280, height: 900 });
  await login(b, ADMIN);
  await goOnAir(a);
  check('another admin sees ON AIR with TX OFF', await waitFor(b, () => document.querySelector('.ps-onair')?.textContent === 'ON AIR' && !document.querySelector('.ps-onair-off').hidden, null, 5000));
  check('a user sees ON AIR without Off', await waitFor(u, () => document.querySelector('.ps-onair')?.textContent === 'ON AIR' && document.querySelector('.ps-onair-off').hidden, null, 5000));
  await shot(u, 'desktop-user-sees-onair');
  await b.click('.ps-onair-off');
  check('emergency off (REST) from another admin', await waitState(a, 'off'));
  check('emergency off: shown in the controlling browser', (await alarm(a)) === 'off (REST)');

  // take-over by another admin
  await goOnAir(a);
  check('other admin: TX view', await openTx(b));
  check('other admin: Take over offered', await waitFor(b, () => [...document.querySelectorAll('.ps-tx-row button')].some((x) => x.textContent === 'Take over' && !x.hidden), null, 5000));
  await b.click('.ps-tx-row button:has-text("Take over")');
  check('take-over: confirmation in the other browser', await waitFor(b, () => !!document.querySelector('dialog.ps-tx-confirm[open]'), null, 10000));
  check('take-over: shown in the first browser', await waitFor(a, () => window.plutosat.state.txAlarm?.reason === 'taken over', null, 5000));
  await b.click('dialog.ps-tx-confirm button:has-text("Cancel")');
  await waitState(b, 'off');
  await b.click('.ps-view button[data-value="datv"]');

  // the page is hidden
  await goOnAir(a);
  await a.evaluate(() => { Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true }); document.dispatchEvent(new Event('visibilitychange')); });
  check('page hidden -> off', await waitState(a, 'off', 4000));
  check('page hidden: shown', (await alarm(a)) === 'page hidden');
  await a.evaluate(() => { Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true }); });

  if (!QUICK) {
    // armed too long (arm_timeout_s = 15 in this daemon's config)
    await a.click('.hd-card[data-type="tx-control"] .ham-seg button[data-value="hold"]');
    await arm(a);
    await a.check('.ps-tx-confirm-check');
    await a.click('.ps-tx-go');                       // hold mode: confirmed, still armed
    check('hold mode: confirmed and armed', await waitState(a, 'armed'));
    check('watchdog: arm timeout -> off', await waitState(a, 'off', 20000));
    check('watchdog: shown as arm timeout', (await alarm(a)) === 'arm_timeout');
    await a.click('.hd-card[data-type="tx-control"] .ham-seg button[data-value="toggle"]');

    // the time limit (timeout_s 10)
    await a.click(`${form} details.ps-adv summary`);
    await a.fill(`${form} input[aria-label="Time limit in seconds"]`, '10');
    await a.click(`${form} button[type=submit]`);
    await waitFor(a, () => window.plutosat.state.tx0?.config?.timeout_s === 10, null, 4000);
    await goOnAir(a);
    check('watchdog: time limit -> off', await waitState(a, 'off', 15000));
    check('watchdog: shown as timeout', (await alarm(a)) === 'timeout');
    await a.fill(`${form} input[aria-label="Time limit in seconds"]`, '900');
    await a.click(`${form} button[type=submit]`);
    await waitFor(a, () => window.plutosat.state.tx0?.config?.timeout_s === 900, null, 4000);
  }

  // latency at other symbol rates
  if (RATES.length) {
    await measureRates(a);
    await a.evaluate(() => window.plutosat.tx.configure({ sym_rate: 333000 }));
    await a.click('.hd-card[data-type="tx-preview"] .ham-seg button[data-value="tx0"]').catch(() => {});
  }

  // the page closes while on air: the daemon switches off (connection closed)
  await goOnAir(a);
  const errorsA = [...a.errors];
  await a.close();
  const slotNow = () => u.evaluate(() => fetch('/api/tx/0').then((r) => r.json()));
  let gone = null;
  const tClose = Date.now();
  while (Date.now() - tClose < 5000) { const s = await slotNow(); if (s.state === 'off') { gone = s; break; } await sleep(100); }
  check('page closed -> off', !!gone, `${Date.now() - tClose} ms`);
  const why = gone?.reason;
  check('page closed: reason disconnected (or the beacon\'s off)', ['disconnected', 'off (REST)', 'off'].includes(why), why);

  // ------------------------------------------------------------ phone
  const p = await newPage({ width: 390, height: 844 }, { deviceScaleFactor: 3, isMobile: true, hasTouch: true });
  await login(p, ADMIN);
  check('phone: TX view', await openTx(p));
  check('phone: control card first', await p.evaluate(() => document.querySelector('.hd-board .hd-card')?.dataset.type === 'tx-control'));
  check('phone: no horizontal scroll', !(await p.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1)));
  await shot(p, 'phone-tx-off');
  await arm(p);
  await sleep(300);
  await shot(p, 'phone-tx-confirm');
  await p.check('.ps-tx-confirm-check');
  await p.click('.ps-tx-go');
  check('phone: on air', await waitState(p, 'on_air'));
  await waitFor(p, () => (window.plutosat.state.txLatency?.preview?.count ?? 0) > 10, null, 15000);
  await sleep(800);
  await shot(p, 'phone-tx-onair');
  await p.evaluate(() => document.querySelector('.hd-card[data-type="tx-preview"]').scrollIntoView());
  await sleep(500);
  await shot(p, 'phone-tx-preview');
  await p.tap('.ps-tx-off');
  check('phone: off', await waitState(p, 'off'));

  const errs = [...errorsA, ...u.errors, ...b.errors, ...p.errors].filter((e) => !/Failed to load resource/.test(e));
  check('no page errors', errs.length === 0, errs.slice(0, 5).join(' | '));
  // nothing left transmitting
  await offRest(u);
  check('left off', (await u.evaluate(() => fetch('/api/tx/0').then((r) => r.json()).then((s) => s.state))) === 'off');
} catch (err) {
  if (!err.done) check('test ran', false, err.stack);
} finally {
  await browser.close();
}
const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length} / ${results.length} passed`);
if (daemon) daemon.kill();
process.exit(failed.length ? 1 : 0);
