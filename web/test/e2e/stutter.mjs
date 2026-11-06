// Playback smoothness of the own DATV downlink in headless Chromium
// (playwright-core): the admin goes on air with the test pattern (its
// clock code, clockcode.js), the page shows rx0 in the DATV view, and for --secs seconds the clock code of the picture
// on screen is read at every animation frame. A freeze is the same code on
// screen while the wall clock goes on; a jump is the code advancing more
// than the wall clock. Logged alongside: every rx0 video / audio message
// (arrival, PTS, DTS, PCR, size, key, the daemon's receive time), every
// uplink message, the player's internal events (arrival-clock lateness and
// trims, frames dropped as late, decoder resets, new timelines), long main
// thread tasks, and 100 ms snapshots of player.stats(), tx.status, rx.status
// and the encoder. The analysis lists each freeze with what happened before it.
//
//   node test/e2e/stutter.mjs --url http://127.0.0.1:18080 --admin try --secs 90 --out DIR [--label lb]
//        [--audio] [--buffer-ms MS] [--source pattern|camera] [--sym-rate 333000] [--modcod qpsk2/3]
//        [--rate-scale 1] [--keyint auto|S] [--no-configure] [--tx-config '{"keyframe_frames": 12}'] [--key-factor K]
//        [--fake-video FILE.y4m --no-overlay]   (a camera file with its own clock code: camera to screen)
//   node test/e2e/stutter.mjs --daemon ../rust/target/release/plutosatd ...   (starts plutosatd --sim)
//
// Headless Chromium encodes AV1 only, with small key frames (~3.5 average
// frames); --key-factor K pads each key frame (an AV1 padding OBU) to K
// average frames, as the H.264 / H.265 encoders of desktop browsers make
// them (~8-20 at these rates). --audio turns the sound on (the audio clock is the master, as in a
// browser where the user clicked "Turn sound on"); without it the video
// plays on the arrival clock. The run switches the transmitter off at the end.
import { chromium } from 'playwright-core';
import { mkdirSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn } from 'node:child_process';

const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? [...a, [v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : true]] : a), []));
const URL0 = args.url ?? 'http://127.0.0.1:18082';
const ADMIN = args.admin ?? 'admin';
const SECS = +(args.secs ?? 90);
const OUT = args.out ?? null;
const LABEL = args.label ?? 'run';
const AUDIO = !!args.audio;
const SOURCE = args.source ?? 'pattern';
if (OUT) mkdirSync(OUT, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let daemon = null;
if (args.daemon) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-stutter-'));
  const port = new globalThis.URL(URL0).port || '18082';
  const cfg = join(dir, 'sim.toml');
  writeFileSync(cfg, [
    '[http]', `listen = "127.0.0.1:${port}"`, `web_root = "${resolve(args.web ?? 'dist')}"`,
    '[auth]', `admin_password = "${ADMIN}"`,
    '[hardware]', 'mode = "sim"',
    '[spectrum]', 'source = "rx0"', 'fps = 30',
    '[nb]', 'enabled = true', 'source = "rx0"',
    '[ft8]', 'enabled = false',
    '[tx]', 'freq_hz = 2405500000', 'offset_hz = 1250000', 'sym_rate = 333000', 'modcod = "qpsk2/3"', 'atten_db = 30', 'callsign = "TEST"',
    '[rx0]', 'sym_rate = 333000', 'offset_hz = 1250000', 'modcod = "auto"', 'auto_start = true', '',
  ].join('\n'));
  daemon = spawn(resolve(args.daemon), ['-c', cfg, '--sim'], { stdio: ['ignore', 'ignore', 'inherit'] });
  process.on('exit', () => daemon.kill());
  for (let i = 0; i < 50; i++) {
    try { await fetch(`${URL0}/api/info`); break; } catch { await sleep(200); }
  }
}

const browser = await chromium.launch({
  headless: true,
  args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required', '--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream',
    ...(args['fake-video'] ? [`--use-file-for-fake-video-capture=${resolve(args['fake-video'])}`] : [])],
});
const ctx = await browser.newContext({ viewport: { width: 1440, height: 1100 }, deviceScaleFactor: 1, colorScheme: 'dark', permissions: ['camera', 'microphone'] });
const page = await ctx.newPage();
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
page.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') errors.push(`${m.type()}: ${m.text()}`); });
const waitFor = async (fn, arg, timeout = 15000) => { try { await page.waitForFunction(fn, arg, { timeout, polling: 100 }); return true; } catch { return false; } };
const step = (s) => console.log(`[${new Date().toISOString().slice(11, 19)}] ${s}`);

// ------------------------------------------------------------------ in the page
// The clock code reader (clockcode.js, the page cannot import the module here).
function instrument() {
  const S = window.__stut = { ...window.__stut, draws: [], raf: [], snaps: [], vin: [], ain: [], up: [], enc: [], ev: [], longtasks: [] };
  const now = () => performance.now();
  const BITS = 20, CHECK = 4, CELLS = 26;
  const layout = (w, h) => { const cell = Math.max(4, Math.floor(w / (CELLS + 2))); const height = Math.max(8, Math.round(h * 0.075)); return { x0: Math.floor((w - cell * CELLS) / 2), y: h - height - Math.max(2, Math.round(h * 0.02)), cell, height }; };
  const sum = (v) => { let s = 0; for (let i = 0; i < BITS; i += 4) s += (v >>> i) & 15; return s & 15; };
  S.read = (g, w, h) => {
    const L = layout(w, h), y = Math.round(L.y + L.height / 2);
    if (y < 0 || y >= h) return null;
    const d = g.getImageData(0, y, w, 1).data;
    const luma = (x) => { const i = Math.max(0, Math.min(w - 1, x)) * 4; return 0.299 * d[i] + 0.587 * d[i + 1] + 0.114 * d[i + 2]; };
    const sample = (i) => { const xc = L.x0 + (i + 0.5) * L.cell; let s = 0; for (const dx of [-L.cell / 6, 0, L.cell / 6]) s += luma(Math.round(xc + dx)); return s / 3; };
    const white = sample(0), black = sample(1);
    if (!(white - black > 60)) return null;
    const thr = (white + black) / 2;
    let v = 0, c = 0;
    for (let i = 0; i < BITS; i++) v = (v << 1) | (sample(2 + i) > thr ? 1 : 0);
    for (let i = 0; i < CHECK; i++) c = (c << 1) | (sample(2 + BITS + i) > thr ? 1 : 0);
    v >>>= 0;
    return sum(v) === c ? v : null;
  };
  const st = window.plutosat, store = st.store;
  store.on('video', (f) => { if (f.source === 0) S.vin.push([now(), f.pts, f.dts, f.pcr, f.key ? 1 : 0, f.payload.length, f.recvUs, f.gap ?? 0, f.discontinuity ? 1 : 0, f.epoch ?? null]); });
  store.on('audio', (f) => { if (f.source === 0) S.ain.push([now(), f.pts, f.payload.length, f.recvUs, f.gap ?? 0, f.discontinuity ? 1 : 0]); });
  try {
    new PerformanceObserver((l) => { for (const e of l.getEntries()) S.longtasks.push([e.startTime, e.duration]); }).observe({ type: 'longtask', buffered: true });
  } catch { /* not supported */ }
  // the encoder's output and what goes up the uplink
  const tx = st.tx;
  const onChunk = tx.encoder.onChunk;
  // --key-factor: key frames padded (an AV1 padding OBU) to that many average
  // delta frames, as the hardware H.264 / H.265 encoders of desktop browsers
  // make them (the rate control then lowers the encoder's rate)
  const kf = S.keyFactor ?? 0;
  let avgDelta = 0;
  const pad = (c) => {
    if (c.kind !== 'video' || c.codec !== 'av1') return;
    if (!c.key) { avgDelta = avgDelta ? avgDelta * 0.95 + c.data.byteLength * 0.05 : c.data.byteLength; return; }
    const want = Math.round(kf * (avgDelta || 2000)) - c.data.byteLength;
    if (want < 16) return;
    const n = want - 4;
    const leb = []; let v = n; do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; leb.push(b); } while (v);
    const out = new Uint8Array(c.data.byteLength + 1 + leb.length + n);
    out.set(c.data, 0); out[c.data.byteLength] = (15 << 3) | 2; out.set(leb, c.data.byteLength + 1);
    c.data = out;
  };
  tx.encoder.onChunk = (c) => { if (kf) pad(c); S.enc.push([now(), c.kind === 'video' ? 1 : 2, c.data.byteLength, c.key ? 1 : 0, c.timestampUs / 1000, tx.encoder.venc?.encodeQueueSize ?? 0]); onChunk(c); };
  S.hookLink = () => {
    const link = tx.link;
    if (!link || link.__hooked) return;
    link.__hooked = true;
    const sb = link.sendBinary.bind(link);
    link.sendBinary = (buf) => { const r = sb(buf); S.up.push([now(), buf[1], buf.byteLength, buf[3] & 1, link.buffered, r ? 1 : 0]); return r; };
  };
  S.hookLink();
  // the player of the view being watched
  S.hookPlayer = (p, name) => {
    if (!p || p.__hooked) return;
    p.__hooked = name;
    S.player = p;
    const ev = (type, x = {}) => S.ev.push([now(), type, x]);
    for (const m of ['_newTimeline', '_videoError', 'reset']) {
      const f = p[m].bind(p);
      p[m] = (...a) => { ev(m, a[0]?.message ? { msg: a[0].message } : {}); return f(...a); };
    }
    const cfgV = p._configureVideo.bind(p);
    p._configureVideo = (f) => { ev('configureVideo', { pts: f.pts }); return cfgV(f); };
    const arr = p.arrival, arrive = arr.arrive.bind(arr);
    if (S.arrivalOpts) Object.assign(arr, S.arrivalOpts);   // --arrival-rise, --arrival-target (ArrivalClock fields)
    arr.arrive = (ticks, t) => {
      const trims = arr.stats.trims, d0 = arr.delay;
      const slack = arrive(ticks, t);
      if (slack < 0) ev('arrivalLate', { slackMs: slack * 1000, delayStepMs: (arr.delay - (d0 ?? arr.delay)) * 1000 });
      if (arr.stats.trims !== trims) ev('arrivalTrim', { delayStepMs: (arr.delay - d0) * 1000 });
      return slack;
    };
    const vq = p.vq, pick = vq.pick.bind(vq);
    vq.pick = (pos) => {
      const n = vq.items.length, head = n ? vq.items[0].ticks : null;
      const r = pick(pos);
      if (r.dropped.length) ev('vqDropped', { n: r.dropped.length, lateMs: (pos - r.dropped[r.dropped.length - 1].ticks) / 90, queued: n, shown: !!r.show });
      if (!r.show && n === 0) S.empty = (S.empty ?? 0) + 1;
      S.lastPick = { pos, head, n };
      return r;
    };
    const fv = p._feedVideo.bind(p);
    p._feedVideo = () => { const before = p.counters.skippedBacklog; fv(); if (p.counters.skippedBacklog !== before) ev('feedSkipped', { n: p.counters.skippedBacklog - before, q: p.vdec?.decodeQueueSize }); };
    p.onDraw = ((orig) => (g, w, h) => {
      const c = S.read(g, w, h);
      S.draws.push([now(), c]);
      orig?.(g, w, h);
    })(p.onDraw);
  };
  // rAF: what is on screen (the player's canvas)
  const raf = () => {
    const p = S.player;
    if (p) {
      const cv = p.canvas;
      const last = S.draws.length ? S.draws[S.draws.length - 1] : null;
      // the canvas shows the last drawn frame: its code (no second read of the canvas)
      S.raf.push([now(), last ? last[1] : null, last ? last[0] : null, cv.width]);
    }
    requestAnimationFrame(raf);
  };
  requestAnimationFrame(raf);
  // 100 ms snapshots
  S.timer = setInterval(() => {
    const p = S.player, s = store.state;
    const ps = p ? p.stats() : null;
    const ts = s.txStatus, rs = s.status0;
    const enc = tx.encoder.stats();
    S.snaps.push({
      t: now(),
      pl: ps && { v: ps.video, a: { fill: ps.audio.fill, target: ps.audio.target, jitter: ps.audio.jitter, ppm: ps.audio.ppm, underruns: ps.audio.underruns, drops: ps.audio.drops, gaps: ps.audio.gaps, dropped: ps.audio.dropped, state: ps.audio.state, enabled: ps.audio.enabled },
        sync: ps.sync, lat: ps.latency, arrival: { delay: p.arrival.delay, late: p.arrival.stats.late, trims: p.arrival.stats.trims, adj: p.arrival.adj }, pending: p.pendingVideo.length, vq: p.vq.length, clock: p.clockSource },
      tx: ts && { state: ts.state, uplink: ts.uplink, mux: ts.mux, frames: ts.frames, rates: ts.rates, latency: ts.latency, cpu: ts.cpu_pct, queue: ts.queue, rx: ts._rx },
      rx: rs && { locked: rs.locked, state: rs.state, fs: rs.fs_state, modcod: rs.modcod, mer: rs.mer_db, c: rs.counters, ts_bitrate: rs.ts_bitrate, frame_rate: rs.frame_rate },
      enc: { out: enc.video.outBps, fps: enc.video.fps, q: enc.video.queue, br: enc.video.bitrate, skip: enc.video.skip, keyBytes: enc.keyBytes, deltaBytes: enc.deltaBytes, c: enc.counters, ms: enc.encodeMs, codec: enc.video.codec, hw: enc.video.hw, mode: enc.video.bitrateMode, abr: enc.audio.bitrate },
      sock: { ...st.socket.stats, buffered: tx.link?.buffered ?? 0, rtt: tx.rtt, pong: st.socket.pong?.queue ?? null },
    });
  }, 100);
}

try {
  step(`${URL0}: login`);
  // the admin login over REST (the trial has no user password: no login page), then the app
  await page.goto(`${URL0}/api/info`);
  const lr = await page.evaluate((pw) => fetch('/api/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: pw }) }).then((r) => r.status), ADMIN);
  if (lr !== 200) throw new Error(`admin login: HTTP ${lr}`);
  await page.goto(URL0);
  if (!(await waitFor(() => !!document.querySelector('.hd-card') && window.plutosat?.state?.role === 'admin', null, 90000))) throw new Error('no admin page');
  const info = await page.evaluate(() => fetch('/api/info').then((r) => r.json()));
  step(`daemon ${info.version ?? ''} hardware ${JSON.stringify(info.hardware ?? {}).slice(0, 160)}`);
  await page.click('.ps-view button[data-value="tx"]');
  await waitFor(() => window.plutosat.state.txLink?.state === 'open' && !!window.plutosat.state.txEncoders, null, 15000);
  const enc = await page.evaluate(() => window.plutosat.state.txEncoders);
  step(`encoders ${JSON.stringify(enc)}`);
  const prefs = { video: SOURCE, audio: 'tone', measure: true };
  if (args.vcodec) prefs.vcodec = args.vcodec;
  if (args['rate-scale']) prefs.rateScale = +args['rate-scale'];
  if (args.keyint) prefs.keyint = args.keyint === 'auto' ? 'auto' : +args.keyint;
  await page.evaluate((p) => window.plutosat.tx.setPrefs(p), prefs);
  if (!args['no-configure']) {
    const patch = { sym_rate: +(args['sym-rate'] ?? 333000), modcod: args.modcod ?? 'qpsk2/3', pilots: !!args.pilots, ...(args['tx-config'] ? JSON.parse(args['tx-config']) : {}) };
    await page.evaluate((x) => window.plutosat.tx.configure(x), patch);
  }
  const arrivalOpts = Object.fromEntries([['rise', args['arrival-rise']], ['target', args['arrival-target']]].filter(([, v]) => v != null).map(([k, v]) => [k, +v]));
  await page.evaluate(([k, a]) => { window.__stut = { keyFactor: k, arrivalOpts: Object.keys(a).length ? a : null }; }, [+(args['key-factor'] ?? 0), arrivalOpts]);
  await page.evaluate(instrument);
  // a camera picture gets the clock code drawn over it (the pattern has it)
  if (SOURCE !== 'pattern' && !args['no-overlay']) {
    await page.evaluate(() => {
      const cap = window.plutosat.tx.vcap, orig = cap._capture.bind(cap);
      const BITS = 20, CELLS = 26;
      const sum = (v) => { let s = 0; for (let i = 0; i < BITS; i += 4) s += (v >>> i) & 15; return s & 15; };
      cap._capture = (t) => {
        const of = cap.onFrame;
        cap.onFrame = (frame, meta) => {
          // redraw with the code of the stamp, then a new frame of the canvas
          const { g, width: w, height: h } = cap;
          const cell = Math.max(4, Math.floor(w / (CELLS + 2))), height = Math.max(8, Math.round(h * 0.075));
          const x0 = Math.floor((w - cell * CELLS) / 2), y = h - height - Math.max(2, Math.round(h * 0.02));
          const v = ((Math.round(meta.captureMs) % (1 << BITS)) + (1 << BITS)) % (1 << BITS);
          const cells = [1, 0]; for (let i = BITS - 1; i >= 0; i--) cells.push((v >>> i) & 1);
          const c = sum(v); for (let i = 3; i >= 0; i--) cells.push((c >>> i) & 1);
          g.fillStyle = '#000'; g.fillRect(x0 - cell, y - 2, cell * (CELLS + 2), height + 4);
          cells.forEach((b, i) => { g.fillStyle = b ? '#fff' : '#000'; g.fillRect(x0 + i * cell, y, cell, height); });
          const ts = frame.timestamp, dur = frame.duration;
          frame.close();
          of(new VideoFrame(cap.canvas, { timestamp: ts, duration: dur }), meta);
        };
        try { orig(t); } finally { cap.onFrame = of; }
      };
    });
  }
  step('arm');
  await waitFor(() => !document.querySelector('.ps-tx-arm')?.disabled, null, 8000);
  await page.click('.ps-tx-arm');
  await waitFor(() => !!document.querySelector('dialog.ps-tx-confirm[open]'), null, 15000);
  await page.evaluate(() => window.__stut.hookLink());
  await page.check('.ps-tx-confirm-check');
  await page.click('.ps-tx-go');
  if (!(await waitFor(() => window.plutosat.state.tx0?.state === 'on_air', null, 10000))) throw new Error('not on air');
  const plan = await page.evaluate(() => window.plutosat.state.txPlan);
  step(`on air: plan video ${plan?.video_bps?.toFixed(0)} bit/s of ${plan?.ts_capacity_bps?.toFixed(0)}, delay ${plan?.delay_ms} ms, keyframe ${plan?.keyframe_ms} ms`);
  await page.click('.ps-view button[data-value="datv"]');
  await waitFor(() => !!window.plutosat.players.get(0), null, 10000);
  if (args['buffer-ms']) await page.evaluate(ms => window.plutosat.players.get(0).setAudioTarget(ms / 1000), +args['buffer-ms']);
  await page.evaluate(() => window.__stut.hookPlayer(window.plutosat.players.get(0), 'datv'));
  if (AUDIO) {
    await page.evaluate(() => window.plutosat.players.get(0).enableAudio());
    step('sound on (audio clock)');
  }
  const ok = await waitFor(() => window.__stut.draws.filter((d) => d[1] != null).length > 10, null, 40000);
  step(ok ? 'rx0 plays, clock code read' : 'rx0: no clock code read yet');
  const t0 = await page.evaluate(() => performance.now());
  for (let s = 0; s < SECS; s += 10) {
    await sleep(Math.min(10, SECS - s) * 1000);
    const x = await page.evaluate(() => { const S = window.__stut, n = S.snaps[S.snaps.length - 1]; return { draws: S.draws.length, ev: S.ev.length, tx: n?.tx?.state, lat: n?.tx?.mux?.late_aus, lock: n?.rx?.locked, v: n?.pl?.v && `${n.pl.v.shown}/${n.pl.v.late}/${n.pl.v.skipped}` }; });
    step(`${s + 10} s: ${JSON.stringify(x)}`);
    if (x.tx !== 'on_air') { step('not on air any more'); break; }
  }
  const data = await page.evaluate((t) => { const S = window.__stut; clearInterval(S.timer); const { read, hookLink, hookPlayer, player, timer, ...rest } = S; return { ...rest, t0: t, plan: window.plutosat.state.txPlan }; }, t0);
  data.errors = errors;
  data.label = LABEL;
  data.args = args;
  await page.evaluate(() => window.plutosat.tx.off()).catch(() => {});
  await page.evaluate(() => fetch('/api/tx/0/off', { method: 'POST' })).catch(() => {});
  if (OUT) writeFileSync(join(OUT, `${LABEL}.json`), JSON.stringify(data));
  const { analyse } = await import('./stutter-analyse.mjs');
  const rep = analyse(data);
  console.log(rep.text);
  if (OUT) writeFileSync(join(OUT, `${LABEL}.txt`), rep.text);
} catch (err) {
  console.log('FAIL', err.stack);
  await page.evaluate(() => fetch('/api/tx/0/off', { method: 'POST' })).catch(() => {});
  process.exitCode = 1;
} finally {
  await browser.close();
  if (daemon) daemon.kill();
}
