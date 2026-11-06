// End-to-end check in headless Chromium (playwright-core) against a running
// plutosatd --sim that serves this build (http.web_root = station/web/dist).
//
//   npm run build
//   plutosatd -c sim.toml --sim          # see README: sim_ts, passwords, web_root
//   node test/e2e/e2e.mjs --url http://127.0.0.1:18080 --user user --admin admin --shots DIR
// or let the test start its own daemon (recommended: a fresh daemon per run):
//   node test/e2e/e2e.mjs --daemon ../rust/target/debug/plutosatd --ts test-ts/av1_opus.ts --shots DIR
//
// Steps: login page, login, connection, tune away by the settings form (no
// signal), tune back by clicking the spectrum (lock), sound on (the
// VideoPanel chip), video frames decoded and shown, A/V offset and audio
// buffer, level meter, mute / unmute, a slot restart (new
// timeline) resyncs, the second receive slot (RX core 2.0: RX 1 on the
// simulator's second signal next to RX 0, its marker on the scope; with a
// daemon of its own also a 1.x core, where RX 1 is not offered), admin
// login shows the radio panel, phone layout puts the video first. Headless Chromium has no H.264 / H.265 / AAC decoders: use an
// AV1 + Opus sim_ts (tools/make-test-ts.mjs) for the decode checks; with
// another codec the test checks that the page says the codec is unsupported.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18080';
const USER = args.user ?? 'user', ADMIN = args.admin ?? 'admin';
const SHOTS = args.shots ?? null;
const EXPECT_DECODE = args['expect-decode'] !== 'false';
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

/** Start `plutosatd --sim` on `url` (the RX core `rxCore`: "2.1", "2.0" or "1.4"). */
async function startDaemon(url, rxCore) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-e2e-'));
  const port = new globalThis.URL(url).port || '18080';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"', args.ts ? `sim_ts = "${resolve(args.ts)}"` : '', `sim_rx_core = "${rxCore}"`,
    // the second signal: 8PSK 2/3 short frames, pilots (RX core 2.1, protocol 1.14)
    ...(rxCore === '2.1' ? ['sim2_modcod = "8psk2/3 short"', 'sim2_pilots = true', 'sim2_esn0_db = 11'] : []),
    '[rx0]', 'sym_rate = 333000', 'offset_hz = 0', 'modcod = "auto"', 'auto_start = true',
    // the simulator's second signal (hardware.sim2_*: 333 kS/s at +1.25 MHz; qpsk3/4 pilots, 2.1: 8psk2/3 short pilots)
    '[rx1]', 'sym_rate = 333000', 'offset_hz = 1250000', 'modcod = "auto"', '',
  ].join('\n'));
  const d = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => d.kill());
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${url}/api/info`); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
  return d;
}

let daemon = null;
if (args.daemon) daemon = await startDaemon(URL0, '2.1');

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok, detail }); console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); };
const shot = async (page, name) => { if (SHOTS) await page.screenshot({ path: join(SHOTS, `${name}.png`) }); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitFor(page, fn, arg, timeout = 15000) {
  try { await page.waitForFunction(fn, arg, { timeout, polling: 200 }); return true; } catch { return false; }
}

async function smallScreens() {
  // ------------------------------------------------------------ phone
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true, colorScheme: 'dark' });
  const p2 = await phone.newPage();
  await p2.goto(URL0);
  await waitFor(p2, () => !!document.querySelector('.ps-login input[type=password]'));
  await p2.fill('.ps-login input[type=password]', USER);
  await p2.click('.ps-login button[type=submit]');
  await waitFor(p2, () => !!document.querySelector('.hd-card'));
  const first = await p2.evaluate(() => document.querySelector('.hd-board .hd-card')?.dataset.type);
  check('phone: video first', first === 'datv-video', first);
  const cols = await p2.evaluate(() => getComputedStyle(document.querySelector('.hd-board')).gridTemplateColumns.split(' ').length);
  check('phone: one column', cols === 1, `${cols}`);
  const overflow = await p2.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);
  check('phone: no horizontal scroll', !overflow);
  await waitFor(p2, () => !!window.plutosat.state.media0?.video?.codec_string, null, 15000);
  if (await p2.evaluate(() => window.plutosat.state.media0?.video?.codec === 'av1')) {
    check('phone: video plays', await waitFor(p2, () => (window.plutosat.players.get(0)?.stats().video.shown ?? 0) > 10, null, 20000));
  }
  await sleep(1500);
  await shot(p2, 'phone-top');
  await p2.evaluate(() => window.scrollTo(0, 900));
  await sleep(800);
  await shot(p2, 'phone-scrolled');
  await phone.close();

  // ------------------------------------------------------------ tablet
  const tab = await browser.newContext({ viewport: { width: 820, height: 1180 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true });
  const p3 = await tab.newPage();
  await p3.goto(URL0);
  await waitFor(p3, () => !!document.querySelector('.ps-login input[type=password]'));
  await p3.fill('.ps-login input[type=password]', USER);
  await p3.click('.ps-login button[type=submit]');
  await waitFor(p3, () => !!document.querySelector('.hd-card'));
  await waitFor(p3, () => (window.plutosat.players.get(0)?.stats().video.shown ?? 0) > 10, null, 20000);
  await sleep(1500);
  await shot(p3, 'tablet');
  await tab.close();
}

const browser = await chromium.launch({
  headless: true,
  args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'],
});

try {
  // phone and tablet first, while the auto-started slot plays (before any retune)
  await smallScreens();

  // ------------------------------------------------------------ desktop
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 1000 }, deviceScaleFactor: 1, colorScheme: 'dark' });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => {
    const url = m.location()?.url ?? '';
    if (m.type() === 'error' && !url.endsWith('/api/login')) errors.push(`${m.text()} [${url}]`);   // the wrong-password attempt is a 401
  });
  page.on('response', (r) => { if (r.status() >= 400 && !r.url().endsWith('/api/login')) errors.push(`HTTP ${r.status()} ${r.url()}`); });
  await page.goto(URL0);

  const loginShown = await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  check('login page shown', loginShown);
  await shot(page, 'desktop-login');
  await page.fill('.ps-login input[type=password]', 'wrong');
  await page.click('.ps-login button[type=submit]');
  check('wrong password rejected', await waitFor(page, () => /Wrong password/.test(document.querySelector('.ps-login .ham-field-error')?.textContent || ''), null, 5000));
  await page.fill('.ps-login input[type=password]', USER);
  await page.click('.ps-login button[type=submit]');
  check('dashboard after login', await waitFor(page, () => !!document.querySelector('.hd-card[data-type="datv-video"]')));
  check('websocket live', await waitFor(page, () => document.querySelector('.ps-conn')?.textContent === 'Live'));
  check('no radio panel for a user', !(await page.$('.hd-card[data-type="radio"]')));

  // 1. the auto-started slot: lock, programme, sound on (a user gesture), video
  check('receiver locked (auto start)', await waitFor(page, () => window.plutosat.state.status0?.locked === true, null, 20000));
  await waitFor(page, () => !!window.plutosat.state.media0?.video?.codec_string, null, 15000);
  // VideoPanel's "Turn sound on" chip (shown while the browser holds audio back)
  const chip = '.hd-card[data-type="datv-video"] .ham-video-sound:not([hidden])';
  await page.waitForSelector(chip, { timeout: 10000 }).catch(() => {});
  if (await page.$(chip)) await page.click(chip);
  const media = await page.evaluate(() => window.plutosat.state.media0);
  const vcodec = media?.video?.codec, acodec = media?.audio?.codec;
  console.log(`programme: ${media?.service?.name} video ${vcodec} (${media?.video?.codec_string}) audio ${acodec}`);
  const decodes = EXPECT_DECODE && vcodec === 'av1';
  if (decodes) {
    check('video frames decoded and shown', await waitFor(page, () => (window.plutosat.players.get(0)?.stats().video.shown ?? 0) > 50, null, 20000));
    if (acodec === 'opus') {
      check('audio playing', await waitFor(page, () => window.plutosat.players.get(0)?.stats().audio.state === 'playing', null, 10000));
      await sleep(5000);
      const st = await page.evaluate(() => window.plutosat.players.get(0).stats());
      console.log(JSON.stringify(st));
      check('clock is the audio', st.sync.clock === 'audio', st.sync.clock);
      check('A/V offset within one frame', st.sync.avOffsetMs != null && Math.abs(st.sync.avOffsetMs) <= 45, `${st.sync.avOffsetMs?.toFixed(1)} ms`);
      await sleep(10000);
      const st2 = await page.evaluate(() => window.plutosat.players.get(0).stats());
      const ev = st2.audio.underruns + st2.audio.drops - st.audio.underruns - st.audio.drops;
      check('audio buffer steady (no underruns / drops over 10 s after start-up)', ev === 0 && st2.audio.fill != null && st2.audio.fill > 0.02,
        `fill ${((st2.audio.fill ?? NaN) * 1000).toFixed(0)} ms, target ${(st2.audio.target * 1000).toFixed(0)} ms (jitter ${(st2.audio.jitter * 1000).toFixed(0)} ms), ${st2.audio.ppm?.toFixed(0)} ppm, start-up underruns ${st.audio.underruns} drops ${st.audio.drops}, after ${st2.audio.underruns} / ${st2.audio.drops}`);
      check('A/V offset still within one frame', st2.sync.avOffsetMs != null && Math.abs(st2.sync.avOffsetMs) <= 45, `${st2.sync.avOffsetMs?.toFixed(1)} ms`);
      check('net→screen latency bounded', st.latency.video != null && st.latency.video < 800, `${st.latency.video?.toFixed(0)} ms`);
      check('sound chip gone once audio runs', !(await page.$(chip)));
      check('mute and volume enabled (the stream has sound)', await page.evaluate(() => {
        const bar = document.querySelector('.hd-card[data-type="datv-video"] .ham-video-bar');
        return [...bar.querySelectorAll('button[aria-label="Mute"], input[type=range]')].every((c) => !c.disabled);
      }));
      check('level meter moves', await waitFor(page, () => parseFloat(document.querySelector('.hd-card[data-type="datv-video"] .ham-video-level i')?.style.width) > 0, null, 5000));
      // mute (the panel's button): gain 0, the audio stays the clock; unmute restores the volume
      const muteBtn = '.hd-card[data-type="datv-video"] .ham-video-bar button[aria-label="Mute"]';
      await page.click(muteBtn);
      await sleep(600);
      const m = await page.evaluate(() => { const p = window.plutosat.players.get(0); return { gain: p.asp.gain?.gain.value, clock: p.stats().sync.clock }; });
      check('mute: gain 0, audio still the clock', m.gain === 0 && m.clock === 'audio', JSON.stringify(m));
      await page.click('.hd-card[data-type="datv-video"] .ham-video-bar button[aria-label="Unmute"]');
      check('unmute: gain back to 1', await waitFor(page, () => window.plutosat.players.get(0).asp.gain?.gain.value === 1, null, 2000));
    }
    await page.click('.hd-card[data-type="datv-video"] .ham-video-bar button:has-text("Stats")');
    await sleep(1200);
    check('stats overlay bottom right, clear of the title', await page.evaluate(() => {
      const card = document.querySelector('.hd-card[data-type="datv-video"]');
      const st = card.querySelector('.ham-video-stats'), title = card.querySelector('.ham-video-title');
      if (!st || st.hidden || st.dataset.pos !== 'bottom-right') return false;
      // the title bar spans the stage; its text is in the child spans
      const a = st.getBoundingClientRect(), stage = card.querySelector('.ham-video-stage').getBoundingClientRect();
      const clear = title.hidden || [...title.children].every((c) => {
        const b = c.getBoundingClientRect();
        return a.top >= b.bottom || a.bottom <= b.top || a.left >= b.right || a.right <= b.left;
      });
      return clear && stage.bottom - a.bottom < 20;
    }));
    await shot(page, 'desktop-locked');

    // 2. the sim plays its TS file in a loop: at the wrap the PTS jumps back
    //    (discontinuity flag): a new timeline; playback must continue
    const before = await page.evaluate(() => window.plutosat.players.get(0).stats());
    const resumed = await waitFor(page, (b) => {
      const s = window.plutosat.players.get(0)?.stats();
      return s && s.sync.timelines > b.sync.timelines && s.video.shown > b.video.shown + 50 && s.audio.state !== 'unsupported';
    }, before, 40000);
    const after = await page.evaluate(() => window.plutosat.players.get(0).stats());
    check('resync at a PTS jump / discontinuity (TS loop): new timeline, frames again', resumed,
      `timelines ${before.sync.timelines}→${after.sync.timelines}, epoch ${before.sync.epoch}→${after.sync.epoch}, kept-audio video drops ${after.sync.videoDrops}, shown ${before.video.shown}→${after.video.shown}, A/V ${after.sync.avOffsetMs?.toFixed(1)} ms`);
  } else {
    const msg = await page.waitForFunction(() => document.querySelector('.ham-video-msg:not([hidden])')?.textContent, null, { timeout: 15000 }).then((h) => h.jsonValue(), () => null);
    check('unsupported codec explained', !!msg && /cannot decode|not supported|secure/i.test(msg), msg ?? '');
    await sleep(4000);
    const st = await page.evaluate(() => window.plutosat.players.get(0)?.stats());
    console.log(`audio without video: state ${st?.audio.state} (${st?.audio.message}) clock ${st?.sync.clock} fill ${st?.audio.fill} underruns ${st?.audio.underruns}`);
    if (st?.audio.state === 'unsupported') {
      // the audio codec cannot be decoded here: mute and volume disabled, the reason as their tooltip
      const c = await page.evaluate(() => {
        const bar = document.querySelector('.hd-card[data-type="datv-video"] .ham-video-bar');
        const b = bar.querySelector('button[aria-label="Mute"], button[aria-label="Unmute"]'), v = bar.querySelector('input[type=range]');
        return { disabled: !!b?.disabled && !!v?.disabled, title: b?.title ?? '' };
      });
      check('no playable sound: mute and volume disabled with the reason', c.disabled && /audio/i.test(c.title), c.title);
    }
    await sleep(1500);
    await shot(page, 'desktop-unsupported');
  }

  // 3. tune away with the settings form: 10491.0 MHz (no simulated carrier there)
  check('symbol rate: a dropdown of the standard rates, no free entry, the running rate shown', await page.evaluate(() => {
    const card = document.querySelector('.hd-card[data-type="datv-control"]');
    const sel = card.querySelector('select[aria-label="Symbol rate"]');
    const vals = [...sel.options].filter((o) => !o.hidden).map((o) => +o.value);
    const help = sel.closest('.ham-field').querySelector('.ham-field-help')?.textContent ?? '';
    return JSON.stringify(vals) === JSON.stringify([33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000, 2000000])
      && !card.querySelector('input[aria-label*="ymbol"]') && /333 kS \(running 333\.333/.test(help);
  }));
  const freq = '.hd-card[data-type="datv-control"] input[aria-label="Downlink frequency in MHz"]';
  await page.fill(freq, '10491.0');
  await page.click('.hd-card[data-type="datv-control"] button[type=submit]');
  // (the offset follows the RX LO: 10491.0 MHz - LNB LO - rx_lo_hz; -3.5 MHz with the default LO of 744.5 MHz)
  check('form tune applied', await waitFor(page, () => {
    const st = window.plutosat.state;
    return Math.abs((st.rx0?.config?.offset_hz ?? 0) - (10491.0e6 - st.lnbLo - st.radio.rx_lo_hz)) < 1;
  }), await page.evaluate(() => `offset ${window.plutosat.state.rx0?.config?.offset_hz}`));
  check('no lock away from the carrier', await waitFor(page, () => !window.plutosat.state.status0?.locked, null, 8000));
  // MODCOD auto with the PLS decoder (protocol 1.9): the header search, not a 22-way count
  const scanSel = '.hd-card[data-type="datv-status"] .ps-scan';
  check('status shows the PLS header search', await waitFor(page, (sel) => /^Searching PLS headers \(pilots on\/off\)/.test(document.querySelector(sel)?.textContent || ''), scanSel, 8000),
    await page.evaluate((sel) => document.querySelector(sel)?.textContent, scanSel));
  await sleep(1500);

  // 4. tune back by clicking the spectrum where the simulated carrier is (offset 0 = the RX LO)
  const target = await page.evaluate(() => { const st = window.plutosat.state; return st.radio.rx_lo_hz + st.lnbLo; });
  await page.evaluate(() => window.scrollTo(0, 0));
  const specEl = await page.$('.ham-spectrum');
  await specEl.scrollIntoViewIfNeeded();
  const box = await specEl.boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height * 0.3);   // the view is the received span
  const tuned = await waitFor(page, (t) => {
    const st = window.plutosat.state; const c = st.rx0?.config;
    return c && Math.abs(st.radio.rx_lo_hz + c.offset_hz + st.lnbLo - t) < 20e3;
  }, target);
  const got = await page.evaluate(() => { const st = window.plutosat.state; return st.radio.rx_lo_hz + st.rx0.config.offset_hz + st.lnbLo; });
  check('spectrum click tunes the slot', tuned, `target ${(target / 1e6).toFixed(4)} MHz, tuned ${(got / 1e6).toFixed(4)} MHz`);
  check('receiver locks again', await waitFor(page, () => window.plutosat.state.status0?.locked === true, null, 20000),
    await page.evaluate(() => `${window.plutosat.state.status0?.state} ${window.plutosat.state.status0?.modcod}`));
  if (decodes) {
    const b2 = await page.evaluate(() => window.plutosat.players.get(0).stats());
    const back = await waitFor(page, (b) => (window.plutosat.players.get(0)?.stats().video.shown ?? 0) > b.video.shown + 25, b2, 20000);
    check('video again after retuning (needs the daemon to find the programme again)', back, back ? '' : `media ${JSON.stringify(await page.evaluate(() => window.plutosat.state.media0))}`);
  }
  await shot(page, 'desktop-retuned');

  // 5. the second receive slot (RX core 2.0): RX 1 on the simulator's
  //    second signal while RX 0 runs on
  const info = await page.evaluate(() => window.plutosat.state.info);
  if (info?.rx_slots?.[1]?.available) {
    check('toolbar marks RX 0 running', await waitFor(page, () => document.querySelector('.hd-toolbar-extra button[data-value="0"]')?.classList.contains('ps-slot-running'), null, 3000));
    await page.click('.hd-toolbar-extra button[data-value="1"]');
    check('RX 1 selected', await waitFor(page, () => window.plutosat.state.slot === 1 && !!document.querySelector('.hd-card[data-type="datv-control"]'), null, 5000));
    check('channel level follows RX 1 before lock', await waitFor(page, () => {
      const card = document.querySelector('.hd-card[data-type="datv-channel-level"]');
      const meter = card?.querySelector('.ham-meter');
      return card?.querySelector('.hd-card-status')?.textContent.includes('RX 1') && meter && !meter.classList.contains('is-off')
        && Number.isFinite(Number(meter.getAttribute('aria-valuenow')));
    }, null, 5000));
    await page.click('.hd-card[data-type="datv-control"] button:has-text("Start")');
    check('RX 1 locks on the second signal (MODCOD auto)', await waitFor(page, () => window.plutosat.state.status1?.locked === true, null, 30000),
      await page.evaluate(() => `${window.plutosat.state.status1?.state} ${window.plutosat.state.status1?.modcod}`));
    const st1 = await page.evaluate(() => window.plutosat.state.status1);
    if (info.short_frames) {
      // RX core 2.1 (our own daemon: the second signal is 8PSK 2/3 short frames, found by a PLS hint)
      if (args.daemon) {
        check('RX 1 found 8psk2/3 short pilots', st1?.modcod === '8psk2/3' && st1?.short === true && st1?.pilots === true, `${st1?.modcod} short ${st1?.short} pilots ${st1?.pilots}`);
        check('status card names the code with the frame size', await waitFor(page, () => /8PSK 2\/3 short \(auto\)/.test(document.querySelector('.hd-card[data-type="datv-status"]')?.textContent ?? ''), null, 5000));
        check('MER bar at the short-frame QEF (6.62 + 0.3 dB)', await waitFor(page, () => /8PSK 2\/3 short needs 6\.92 dB/.test(document.querySelector('.hd-card[data-type="datv-status"]')?.innerHTML ?? ''), null, 5000));
      }
      const form = await page.evaluate(() => {
        const card = document.querySelector('.hd-card[data-type="datv-control"]');
        const opts = [...card.querySelectorAll('select[aria-label="MODCOD"] option')].map((o) => o.value);
        const sw = [...card.querySelectorAll('label.ham-switch')].find((l) => l.textContent.includes('Short frames'));
        return { opts, shortShown: !!sw && !sw.hidden };
      });
      check('RX settings offer 8PSK and short frames', form.opts.includes('8psk3/5') && form.opts.includes('8psk9/10') && form.shortShown, JSON.stringify(form));
    } else {
      check('RX 1 found qpsk3/4 pilots', st1?.modcod === 'qpsk3/4' && st1?.pilots === true, `${st1?.modcod} pilots ${st1?.pilots}`);
    }
    check('RX 0 still locked', await page.evaluate(() => window.plutosat.state.status0?.locked === true && window.plutosat.state.rx0?.running === true));
    check('RX 0 on the scope as a dim marker', await waitFor(page, () => {
      const m = document.querySelector('.ps-pan')?.psPan?.spectrum?.markers ?? [];
      return m.some((x) => x.label === 'RX 0' && x.dim);
    }, null, 5000));
    check('status card shows the LLR queue', await waitFor(page, () => {
      const t = document.querySelector('.hd-card[data-type="datv-status"]')?.textContent ?? '';
      return /LLR queue/.test(t);
    }, null, 5000));
    // a rate that does not fit next to RX 0 (2 MS/s + 333 kS/s > 2.28 MS/s) is refused in the form
    const fits = await page.evaluate(() => {
      const sel = document.querySelector('.hd-card[data-type="datv-control"] select[aria-label="Symbol rate"]');
      sel.value = '2000000';
      sel.dispatchEvent(new Event('change'));
      const help = sel.closest('.ham-field').querySelector('.ham-field-error, .ham-field-help')?.textContent ?? '';
      const apply = document.querySelector('.hd-card[data-type="datv-control"] button[type=submit]');
      return { help, disabled: apply.disabled };
    });
    check('combined symbol rate limit shown, Apply disabled', /together/.test(fits.help) && fits.disabled, fits.help);
    await shot(page, 'desktop-rx1');
    await page.click('.hd-card[data-type="datv-control"] button:has-text("Stop")');
    check('RX 1 stopped, RX 0 runs on', await waitFor(page, () => window.plutosat.state.rx1?.running === false && window.plutosat.state.status0?.locked === true, null, 5000));
    await page.click('.hd-toolbar-extra button[data-value="0"]');
    await waitFor(page, () => window.plutosat.state.slot === 0, null, 3000);
  } else {
    check('RX 1 not offered without RX core 2.0', await page.evaluate(() => document.querySelector('.hd-toolbar-extra button[data-value="1"]')?.disabled === true));
  }

  const errorsBeforeLogout = errors.slice();
  // admin
  await page.click('.ps-toolbar-right button:has-text("Log out")').catch(() => {});
  // log out returns to the login page (user password set): log in as admin
  check('logout returns to the login page', await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]')));
  await page.fill('.ps-login input[type=password]', ADMIN);
  await page.click('.ps-login button[type=submit]');
  check('admin sees the radio panel', await waitFor(page, () => !!document.querySelector('.hd-card[data-type="radio"]')));
  await sleep(2500);
  await shot(page, 'desktop-admin');
  // (401s right after logging out are expected: requests still in flight)
  const real = [...errorsBeforeLogout, ...errors.slice(errorsBeforeLogout.length).filter((e) => !/401/.test(e))];
  check('no page errors', real.length === 0, real.join(' | '));
  await ctx.close();

  // a 1.x RX core (own daemon): RX 1 not offered, with the reason
  if (args.daemon) {
    const url1 = URL0.replace(/:(\d+)/, (_, p) => `:${+p + 1}`);
    const d1 = await startDaemon(url1, '1.4');
    const c1 = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    const p1 = await c1.newPage();
    await p1.goto(url1);
    await waitFor(p1, () => !!document.querySelector('.ps-login input[type=password]'));
    await p1.fill('.ps-login input[type=password]', USER);
    await p1.click('.ps-login button[type=submit]');
    await waitFor(p1, () => !!document.querySelector('.hd-card'));
    const b = await p1.evaluate(() => {
      const x = document.querySelector('.hd-toolbar-extra button[data-value="1"]');
      return { disabled: x?.disabled, title: x?.title ?? '' };
    });
    check('RX core 1.x: RX 1 disabled, the reason in its tooltip', b.disabled === true && /RX core 2\.0/.test(b.title), b.title);
    check('RX core 1.x: RX 0 locks', await waitFor(p1, () => window.plutosat.state.status0?.locked === true, null, 20000));
    await c1.close();
    d1.kill();
  }

} finally {
  await browser.close();
}

const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
