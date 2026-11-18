// End-to-end check of the Narrowband view in headless Chromium
// (playwright-core) against plutosatd --sim (its synthetic QO-100 NB
// transponder: CW beacons, keyed CW and voice-like SSB stations over noise).
//
//   npm run build
//   node test/e2e/nb.mjs --daemon ../rust/target/debug/plutosatd --shots DIR
//   node test/e2e/nb.mjs --url http://127.0.0.1:18080 --user user --shots DIR   # a running daemon
//
// Steps: the view opens a receiver (nb.open) and the overview; tune to a
// simulated CW station by clicking the overview and then the zoom (the dial
// lands on the carrier, the passband covers it); sound plays (no underruns
// after the start); the S-meter follows the keying; USB on a voice station
// (click = dial 1 kHz below); a second browser gets a second receiver and
// sees the first one's marker; eight browsers: the eighth gets "no free
// channel" (seven user channels, nbiq 2.1) with the holders listed and can
// watch the overview only, and gets a receiver once one is free; leaving the view closes the receiver; phone
// layout (waterfall and receiver first, no horizontal scroll); screenshots.
// FT8: the simulated band has no FT8 signals, so the test synthesizes a slot
// (plutosat-ft8's encoder, ft8-slot.mjs) and feeds it as the session's
// kind-5 blocks into the page's decoder (the real path from NbFt8.push on:
// UTC mapping, the bundled worker and wasm, DecodeList, select -> marker);
// the session's own blocks are held back meanwhile.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';
import { ft8Slot } from './ft8-slot.mjs';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18094';
const USER = args.user ?? 'user', ADMIN = args.admin ?? 'admin';
const SHOTS = args.shots ?? null;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });
const LNB = 9750e6;

let daemon = null;
if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-nb-e2e-'));
  const port = new globalThis.URL(URL0).port || '18094';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve('dist')}"`,
    '[auth]', `user_password = "${USER}"`, `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"', '',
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
  try { await page.waitForFunction(fn, arg, { timeout, polling: 200 }); return true; } catch { return false; }
}

const browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
const contexts = [];

/** A logged-in page in the Narrowband view (the tab is clicked: a user gesture, like a person would). */
async function nbPage(opts = {}) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 1000 }, colorScheme: 'dark', ...opts });
  contexts.push(ctx);
  const page = await ctx.newPage();
  page.errors = [];
  page.on('pageerror', (e) => page.errors.push(e.message));
  page.on('console', (m) => { if (m.type() === 'error') page.errors.push(m.text()); });
  await page.goto(URL0);
  await waitFor(page, () => !!document.querySelector('.ps-login input[type=password]'));
  await page.fill('.ps-login input[type=password]', USER);
  await page.click('.ps-login button[type=submit]');
  await waitFor(page, () => !!document.querySelector('.hd-card'));
  await waitFor(page, () => window.plutosat.state.conn.state === 'open');
  await page.click('.ps-view button:has-text("Narrowband")');
  await waitFor(page, () => !!document.querySelector('.hd-card[data-type="nb-receiver"]'));
  return page;
}

const state = (page) => page.evaluate(() => {
  const s = window.plutosat.state;
  return { nbState: s.nbState, session: s.nbSession, want: s.nbWant, table: s.nbTable, client: s.client, error: s.nbError, lnbLo: s.lnbLo };
});

/** Click a downlink frequency on a panadapter card (its current view). */
async function clickAt(page, type, hz, yFrac = 0.25) {
  const g = await page.evaluate(([t]) => {
    const host = document.querySelector(`.hd-card[data-type="${t}"] .ps-pan`);
    const v = host.psPan.view, sp = host.querySelector('.ham-spectrum').getBoundingClientRect();
    return { start: v.start, span: v.span, x: sp.x, y: sp.y, w: sp.width, h: sp.height };
  }, [type]);
  const x = g.x + ((hz - g.start) / g.span) * g.w;
  await page.mouse.click(x, g.y + g.h * yFrac);
  return g;
}

/** Meter readings (dBFS) of this page over `ms`. */
const meterSamples = (page, ms) => page.evaluate((t) => new Promise((res) => {
  const out = [];
  const off = window.plutosat.store.on('nb.meter', (f) => out.push(f.levelDb));
  setTimeout(() => { off(); res(out); }, t);
}), ms);

/**
 * Feed a synthesized slot into the page's FT8 decoder as kind-5 blocks of a
 * fake session, on a timeline `ago` seconds in the past (arrival stamps).
 * Returns the UTC (s) of the slot.
 */
async function feedFt8(page, pcm, { lead = 3.2, period = 15, ago = 40 } = {}) {
  return page.evaluate(async ([b64, lead, period, ago]) => {
    const raw = atob(b64), bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    const pcm = new Int16Array(bytes.buffer);
    const ft8 = window.plutosat.nb.ft8;
    if (!ft8._push) { ft8._push = ft8.push.bind(ft8); ft8.push = () => {}; }   // hold back the session's own audio
    ft8.reset();
    const nowUtc = Date.now() / 1000, nowPerf = performance.now() / 1000;
    const slot = Math.floor((nowUtc - ago) / period) * period;
    const s0 = slot - lead;              // UTC of counter 0
    for (let c = 0; c + 360 <= pcm.length; c += 360) {
      const utcEnd = s0 + (c + 360) / 12000 + 0.003 + (c % 7) / 1000;
      ft8._push({ session: 9999, counter: c, samples: 360, sampleRate: 12000, recvUs: null, at: utcEnd - nowUtc + nowPerf, pcm: pcm.slice(c, c + 360) });
      if (c % 36000 === 0) await new Promise((r) => setTimeout(r, 0));
    }
    return slot;
  }, [Buffer.from(pcm.buffer).toString('base64'), lead, period, ago]);
}

try {
  // ------------------------------------------------------------ A: open, overview, zoom
  const a = await nbPage();
  check('A: the view opens a receiver', await waitFor(a, () => window.plutosat.state.nbState === 'open' && !!window.plutosat.state.nbSession));
  const counts = await a.evaluate(() => new Promise((res) => {
    const c = { overview: 0, zoom: 0, audio: 0, meter: 0 }, st = window.plutosat.store;
    const offs = [st.on('nb.spectrum', () => c.overview++), st.on('nb.zoom', () => c.zoom++), st.on('nb.audio', () => c.audio++), st.on('nb.meter', () => c.meter++)];
    setTimeout(() => { offs.forEach((f) => f()); res(c); }, 3000);
  }));
  check('A: overview ~30 fps, zoom ~11.7 fps, audio 33/s, meter 10/s',
    counts.overview >= 60 && counts.zoom >= 25 && counts.audio >= 80 && counts.meter >= 22, JSON.stringify(counts));
  check('A: band plan strip on the overview', await a.evaluate(() => document.querySelector('.hd-card[data-type="nb-overview"] .ham-spectrum').classList.contains('has-channels')));

  // ------------------------------------------------------------ CW: click the overview, then the zoom
  await a.click('.hd-card[data-type="nb-receiver"] button:has-text("CW")');
  check('A: CW mode, 500 Hz filter', await waitFor(a, () => window.plutosat.state.nbSession?.mode === 'cw' && window.plutosat.state.nbSession?.filter_hz === 500, null, 5000));
  const CW = 10489.525e6;            // the simulated "CQ CQ DE DL1ABC" station (-88 dBFS)
  await clickAt(a, 'nb-overview', CW);
  const coarse = await waitFor(a, (t) => Math.abs(window.plutosat.state.nbSession?.freq_hz + window.plutosat.state.lnbLo - t) < 1500, CW, 5000);
  let s = await state(a);
  check('A: overview click tunes near the CW station (CW: dial = the carrier)', coarse, `dial ${((s.session?.freq_hz + s.lnbLo) / 1e6).toFixed(6)} MHz`);
  await sleep(1500);                 // the zoom follows the channel
  await clickAt(a, 'nb-zoom', CW);
  const fine = await waitFor(a, (t) => Math.abs(window.plutosat.state.nbSession?.freq_hz + window.plutosat.state.lnbLo - t) < 60, CW, 5000);
  s = await state(a);
  const pb = s.session?.passband_hz ?? [0, 0];
  check('A: zoom click puts the carrier at the pitch (within 60 Hz), inside the passband', fine && CW - LNB >= pb[0] && CW - LNB <= pb[1],
    `dial ${((s.session?.freq_hz + s.lnbLo) / 1e6).toFixed(6)} MHz, passband ${pb.map((x) => ((x + LNB) / 1e6).toFixed(6)).join('..')}`);

  // ------------------------------------------------------------ fine tuning: wheel over the zoom, the endless knob
  const dialOf = () => a.evaluate(() => window.plutosat.state.nbWant.freq_hz);
  const d0 = await dialOf();
  const zb = await a.evaluate(() => { const r = document.querySelector('.hd-card[data-type="nb-zoom"] .ham-spectrum').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; });
  await a.mouse.move(zb.x, zb.y);
  for (let i = 0; i < 3; i++) { await a.mouse.wheel(0, -100); await sleep(60); }
  await sleep(300);
  const d1 = await dialOf();
  check('A: the wheel over the zoom tunes in CW steps (10 Hz)', d1 !== d0 && Math.abs(d1 - d0) % 10 === 0 && Math.abs(d1 - d0) <= 100, `${d0} -> ${d1} (${d1 - d0} Hz)`);
  const knob = await a.evaluate(() => { const r = [...document.querySelectorAll('.hd-card[data-type="nb-receiver"] .ham-knob')].find((k) => k.textContent.includes('Tune')).querySelector('svg').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; });
  await a.mouse.move(knob.x, knob.y);
  await a.mouse.down();
  await a.mouse.move(knob.x, knob.y - 30, { steps: 6 });     // 30 px at 6 px per detent: 5 steps up
  await a.mouse.up();
  await sleep(300);
  const d2 = await dialOf();
  check('A: the endless Tune knob: 5 detents = +50 Hz in CW', d2 - d1 === 50, `${d1} -> ${d2}`);
  // back onto the carrier for the sound checks
  await a.evaluate((hz) => window.plutosat.nb.set({ freq_hz: hz }), d0);
  await sleep(300);

  // ------------------------------------------------------------ sound
  const sound = '.hd-card[data-type="nb-receiver"] .ps-nb-sound:not([hidden])';
  if (await a.$(sound)) await a.click(sound);
  check('A: sound runs (AudioStreamPlayer playing)', await waitFor(a, () => { const st = window.plutosat.nb.audio.stats(); return st.running && st.playing; }, null, 8000));
  await sleep(3000);                 // start-up: the first 3 s run with a reserve
  const s1 = await a.evaluate(() => window.plutosat.nb.audio.stats());
  const meters = await meterSamples(a, 6000);
  const s2 = await a.evaluate(() => window.plutosat.nb.audio.stats());
  check('A: no underruns or drops after the start (6 s)', s2.underruns === s1.underruns && s2.drops === s1.drops && s2.fill > 0.02,
    `fill ${(s2.fill * 1000).toFixed(0)} ms, target ${(s2.target * 1000).toFixed(0)} ms (min ${(s2.minTarget * 1000).toFixed(0)}, jitter ${(s2.jitter * 1000).toFixed(0)} ms), underruns ${s2.underruns}, drops ${s2.drops}, gaps ${s2.gaps}, blocks ${s2.blocks}`);
  const level = await a.evaluate(() => window.plutosat.nb.audio.level());
  check('A: audible level', level > 0.2, level.toFixed(2));
  const lo = Math.min(...meters), hi = Math.max(...meters);
  check('A: S-meter follows the CW keying', meters.length >= 50 && hi - lo > 8, `${meters.length} readings, ${lo.toFixed(1)} .. ${hi.toFixed(1)} dBFS`);
  const sText = await a.evaluate(() => document.querySelector('.hd-card[data-type="nb-receiver"] .ham-meter-value')?.textContent);
  check('A: S-meter shows S units', /^S\d/.test(sText ?? ''), sText);
  await shot(a, 'nb-desktop-cw');

  // ------------------------------------------------------------ USB on a voice station
  await a.click('.hd-card[data-type="nb-receiver"] button:has-text("USB")');
  await waitFor(a, () => window.plutosat.state.nbSession?.mode === 'usb', null, 5000);
  const VOICE = 10489.665e6;          // -76 dBFS voice-like USB signal
  await clickAt(a, 'nb-overview', VOICE + 1000);  // click into the signal: heard at +1 kHz
  const usb = await waitFor(a, (t) => Math.abs(window.plutosat.state.nbSession?.freq_hz + window.plutosat.state.lnbLo - t) < 1500, VOICE, 5000);
  s = await state(a);
  check('A: USB click: dial 1 kHz below the click', usb, `dial ${((s.session?.freq_hz + s.lnbLo) / 1e6).toFixed(6)} MHz`);
  await sleep(1500);
  // the simulated voice pauses in a quarter of its 6 s talk spurts (seed 7: 18 s from about 18 s
  // after the daemon start): listen up to 21 s
  let vm = [];
  for (let i = 0; i < 6 && !(Math.max(...vm) > -88); i++) vm = vm.concat(await meterSamples(a, 3500));
  check('A: S-meter higher on the strong SSB station than on the band noise', Math.max(...vm) > -88, `max ${Math.max(...vm).toFixed(1)} dBFS over ${(vm.length / 10).toFixed(1)} s`);
  await shot(a, 'nb-desktop-usb');

  // ------------------------------------------------------------ FT8: callsign, decoder on, a synthesized slot
  await a.click('button:has-text("Settings")');
  await a.fill('.ps-settings input[placeholder^="e.g."]', 'dl1abc');
  await a.click('.ps-settings button:has-text("Done")');
  check('FT8: my callsign saved (upper case, kept in the browser)', await waitFor(a, () => window.plutosat.state.myCall === 'DL1ABC'
    && JSON.parse(localStorage.getItem('plutosat-settings')).myCall === 'DL1ABC', null, 3000),
    JSON.stringify(await a.evaluate(() => [window.plutosat.state.myCall, localStorage.getItem('plutosat-settings')])));
  await a.click('.hd-card[data-type="nb-receiver"] .ps-ft8-mode button:has-text("FT8")');
  check('FT8: the decoder (worker + wasm from dist) is running', await waitFor(a, () => window.plutosat.state.ft8State === 'running', null, 10000),
    JSON.stringify(await a.evaluate(() => [window.plutosat.state.ft8State, window.plutosat.state.ft8Error])));
  const slotPcm = await ft8Slot([
    { text: 'CQ G4ABC IO91', freq: 800, snr: -8 },
    { text: 'DL1ABC F4XYZ JN18', freq: 1650, snr: -14 },
    { text: 'EA4XYZ ON4ABC -12', freq: 2300, snr: -17 },
  ]);
  const t0 = Date.now();
  const ftSlot = await feedFt8(a, slotPcm);
  const decoded = await waitFor(a, () => document.querySelectorAll('.hd-card[data-type="nb-decodes"] .ham-decodes-row').length >= 3, null, 10000);
  const rows = await a.evaluate(() => [...document.querySelectorAll('.hd-card[data-type="nb-decodes"] .ham-decodes-row')].map((r) => ({ text: r.textContent, me: r.classList.contains('is-me'), cq: r.classList.contains('is-cq') })));
  const st = await a.evaluate(() => window.plutosat.state.ft8Stats);
  check('FT8: all three decodes in the decode list', decoded && ['CQ G4ABC IO91', 'DL1ABC F4XYZ JN18', 'EA4XYZ ON4ABC -12'].every((m) => rows.some((r) => r.text.includes(m))),
    `${rows.map((r) => r.text).join(' | ')} (${Date.now() - t0} ms, ${st.ms} ms decode, clock ${st.clock})`);
  const slotRow = await a.evaluate(() => document.querySelector('.hd-card[data-type="nb-decodes"] .ham-decodes-cycle-row')?.textContent);
  const hhmmss = new Date(ftSlot * 1000).toISOString().slice(11, 19);
  check('FT8: the slot time is the UTC of the synthesized slot (browser clock)', slotRow === hhmmss, `${slotRow} (expected ${hhmmss})`);
  check('FT8: dt about 0 (UTC mapping within 0.1 s)', await a.evaluate(() => window.plutosat.nb.ft8.history.slice(-3).every((r) => Math.abs(r.dt) <= 0.1)),
    JSON.stringify(await a.evaluate(() => window.plutosat.nb.ft8.history.slice(-3).map((r) => r.dt))));
  check('FT8: the message to my call is highlighted, the CQ marked', rows.some((r) => r.me && r.text.includes('DL1ABC F4XYZ')) && rows.some((r) => r.cq && r.text.includes('CQ G4ABC')));
  check('FT8: the newest decode under the S-meter', await a.evaluate(() => /FT8 \d+/.test(document.querySelector('.ps-ft8-strip .ps-ft8-state')?.textContent ?? '')
    && !!document.querySelector('.ps-ft8-strip .ps-ft8-text')?.textContent.match(/IO91|JN18|-12/)));
  await a.click('.hd-card[data-type="nb-decodes"] .ham-decodes-row:has-text("CQ G4ABC")');
  const selMark = await a.evaluate(() => {
    const s = window.plutosat.state, w = s.nbWant;
    const m = document.querySelector('.hd-card[data-type="nb-zoom"] .ps-pan').psPan.spectrum.markers.find((x) => x.label === 'G4ABC');
    return { sel: s.ft8Selected?.call, rf: s.ft8Selected?.rfHz, want: w.freq_hz + s.lnbLo + 800, marker: m?.hz, onOverview: document.querySelector('.hd-card[data-type="nb-overview"] .ps-pan').psPan.spectrum.markers.some((x) => x.label === 'G4ABC') };
  });
  check('FT8: a click highlights the signal on the zoom and the overview (dial + audio frequency, no retune)', selMark.sel === 'G4ABC' && Math.abs(selMark.rf - selMark.want) < 3 && selMark.marker === selMark.rf && selMark.onOverview,
    JSON.stringify(selMark));
  await sleep(500);
  await shot(a, 'nb-desktop-ft8');
  await a.click('.hd-card[data-type="nb-receiver"] .ps-ft8-mode button:has-text("Off")');
  check('FT8: off stops the decoder', await waitFor(a, () => window.plutosat.state.ft8State === 'off', null, 3000));

  // ------------------------------------------------------------ B: a second receiver
  const b = await nbPage();
  check('B: a second session', await waitFor(b, () => window.plutosat.state.nbState === 'open'));
  const sa = await state(a), sb = await state(b);
  check('A and B have different sessions and channels', sa.session && sb.session && sa.session.id !== sb.session.id && sa.session.channel !== sb.session.channel,
    `A ${sa.session?.id}/ch${sa.session?.channel}, B ${sb.session?.id}/ch${sb.session?.channel}`);
  check('A sees B\'s receiver (table and marker)', await waitFor(a, (cl) => (window.plutosat.state.nbTable?.sessions || []).some((x) => x.client === cl)
    && document.querySelector('.hd-card[data-type="nb-overview"] .ps-pan').psPan.spectrum.markers.some((m) => m.dim), sb.client, 6000));
  const marks = await a.evaluate(() => document.querySelector('.hd-card[data-type="nb-overview"] .ps-pan').psPan.spectrum.markers
    .map((m) => ({ own: !!m.own, dim: !!m.dim, label: m.label, passband: m.passband })));
  check('A: own marker (accent, "You") and B as a dimmed marker with its passband', marks.filter((m) => m.own).length === 1 && marks.some((m) => m.dim && m.passband?.length === 2),
    JSON.stringify(marks));

  // ------------------------------------------------------------ C..G fill the channels, E (the eighth) gets none
  const fill = [];
  for (let i = 0; i < 5; i++) {
    const p = await nbPage();
    check(`receiver ${i + 3} of 7`, await waitFor(p, () => window.plutosat.state.nbState === 'open'));
    fill.push(p);
  }
  const [c] = fill;
  const table = () => (window.plutosat.state.nbTable?.channel_table || []).map((x) => `${x.channel}:${x.state}`).join(' ');
  const full = '0:session 1:session 2:session 3:session 4:overview 5:session 6:session 7:session';
  check('channel table: 0..7 in use, the overview on 4', await waitFor(a, (f) => (window.plutosat.state.nbTable?.channel_table || []).map((x) => `${x.channel}:${x.state}`).join(' ') === f, full, 6000),
    await a.evaluate(table));
  const e = await nbPage();
  check('E (eighth): "no free channel"', await waitFor(e, () => window.plutosat.state.nbState === 'full'), JSON.stringify((await state(e)).error));
  check('E: the holders are listed', await waitFor(e, () => document.querySelectorAll('.hd-card[data-type="nb-receiver"] .ps-nb-holders li').length === 7, null, 6000));
  await sleep(800);
  await shot(e, 'nb-desktop-full');
  await e.click('.hd-card[data-type="nb-receiver"] button:has-text("Watch the overview only")');
  check('E: watching the overview only', await waitFor(e, () => window.plutosat.state.nbState === 'watch', null, 3000));
  const eov = await e.evaluate(() => new Promise((res) => { let n = 0; const off = window.plutosat.store.on('nb.spectrum', () => n++); setTimeout(() => { off(); res(n); }, 2000); }));
  check('E: the overview stays live', eov > 30, `${eov} frames in 2 s`);
  // B leaves the view (back to DATV): its channel is free again
  await b.click('.ps-view button:has-text("DATV RX")');
  check('B leaves the view: its session closes', await waitFor(a, (cl) => !(window.plutosat.state.nbTable?.sessions || []).some((x) => x.client === cl), sb.client, 6000));
  await e.click('.hd-card[data-type="nb-receiver"] button:has-text("Get a receiver")');
  check('E gets a receiver once one is free', await waitFor(e, () => window.plutosat.state.nbState === 'open', null, 6000));

  // ------------------------------------------------------------ phone (C makes room)
  await c.click('.ps-view button:has-text("DATV RX")');
  await sleep(1000);
  const phone = await nbPage({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true });
  check('phone: a receiver', await waitFor(phone, () => window.plutosat.state.nbState === 'open'));
  const order = await phone.evaluate(() => [...document.querySelectorAll('.hd-board .hd-card')].slice(0, 2).map((x) => x.dataset.type));
  check('phone: waterfall, then the receiver', order[0] === 'nb-overview' && order[1] === 'nb-receiver', order.join(', '));
  check('phone: no horizontal scroll', !(await phone.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1)));
  check('phone: VFO, S-meter and sound controls in the first screen', await phone.evaluate(() => {
    const card = document.querySelector('.hd-card[data-type="nb-receiver"]');
    return ['.ps-nb-freq', '.ps-nb-smeter', '.ps-nb-audio'].every((q) => { const r = card.querySelector(q)?.getBoundingClientRect(); return r && r.bottom <= window.innerHeight + 2; });
  }));
  await sleep(1500);
  await shot(phone, 'nb-phone');
  await phone.evaluate(() => window.scrollTo(0, 700));
  await sleep(500);
  await shot(phone, 'nb-phone-scrolled');

  // phone: FT8 decodes open under the S-meter (no decodes card in the phone layout)
  await phone.evaluate(() => window.scrollTo(0, 0));
  await phone.tap('.hd-card[data-type="nb-receiver"] .ps-ft8-mode button:has-text("FT8")');
  await waitFor(phone, () => window.plutosat.state.ft8State === 'running', null, 10000);
  await feedFt8(phone, slotPcm);
  check('phone: decodes arrive (strip under the S-meter)', await waitFor(phone, () => /IO91|JN18|-12/.test(document.querySelector('.ps-ft8-strip .ps-ft8-text')?.textContent ?? ''), null, 10000));
  await phone.tap('.ps-ft8-strip');
  const inl = await phone.evaluate(() => {
    const card = document.querySelector('.hd-card[data-type="nb-receiver"]');
    const m = card.querySelector('.ps-nb-smeter').getBoundingClientRect(), l = card.querySelector('.ps-ft8-inline.ham-decodes')?.getBoundingClientRect();
    return { rows: card.querySelectorAll('.ps-ft8-inline .ham-decodes-row').length, below: l ? l.top >= m.bottom - 1 : false, h: l?.height ?? 0, inCard: l ? l.bottom <= card.getBoundingClientRect().bottom + 1 : false };
  });
  check('phone: the decode list opens under the S-meter, inside the receiver card', inl.rows >= 3 && inl.below && inl.inCard && inl.h > 150, JSON.stringify(inl));
  await sleep(400);
  await shot(phone, 'nb-phone-ft8');
  await phone.tap('.ps-ft8-strip');
  check('phone: and collapses again', await phone.evaluate(() => document.querySelector('.ps-ft8-inline').hidden && !document.querySelector('.ps-nb-row').closest('.is-decodes')));

  const errs = [a, b, ...fill, e, phone].flatMap((p) => p.errors);
  check('no page errors', errs.length === 0, errs.join(' | '));
} finally {
  for (const c of contexts) await c.close().catch(() => {});
  await browser.close();
}

const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
