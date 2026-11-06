// Browser MP2 fallback against a simulator serving this build.
// node test/e2e/mp2.mjs /path/to/plutosatd /path/to/av1_mp2.ts
// The fixture must use MPEG-1/2 Layer II; AV1 permits video checks in Chromium.
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createServer } from 'node:net';
import { spawn } from 'node:child_process';
assert.ok(process.argv[2] && process.argv[3], 'pass a daemon binary and AV1/MP2 TS');
const listener = createServer();
await new Promise(r => listener.listen(0, '127.0.0.1', r));
const port = listener.address().port;
await new Promise(r => listener.close(r));
const dir = mkdtempSync(join(tmpdir(), 'plutosat-mp2-e2e-'));
writeFileSync(join(dir, 'sim.toml'), `[http]\nlisten = "127.0.0.1:${port}"\nweb_root = "${resolve('dist')}"\n[auth]\nuser_password = "user"\nadmin_password = "admin"\n[hardware]\nmode = "sim"\nsim_ts = "${resolve(process.argv[3])}"\n[rx0]\nsym_rate = 333333\nauto_start = true\n`);
const daemon = spawn(resolve(process.argv[2]), ['-c', join(dir, 'sim.toml'), '--sim'], { stdio: 'ignore' });
let browser;
try {
  const url = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 100; i++) {
    try { await fetch(`${url}/api/info`); break; } catch { await new Promise(r => setTimeout(r, 100)); }
  }
  browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
  for (const mode of ['native', 'unsupported', 'missing']) {
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    if (mode === 'missing') await context.addInitScript(() => Object.defineProperty(globalThis, 'AudioDecoder', { value: undefined, configurable: true }));
    if (mode === 'unsupported') await context.addInitScript(() => {
      const supported = AudioDecoder.isConfigSupported.bind(AudioDecoder);
      AudioDecoder.isConfigSupported = cfg => /^mp4a\.6[B9]$/i.test(cfg.codec) ? Promise.resolve({ supported: false, config: cfg }) : supported(cfg);
    });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(url);
    await page.locator('.ps-login input[type=password]').fill('user');
    await page.locator('.ps-login button[type=submit]').click();
    await page.waitForFunction(() => window.plutosat?.state.media0?.audio?.codec_id === 18);
    await page.evaluate(mode => {
      const p = window.plutosat.players.get(0);
      p.setAudioTarget(0.6);
      window.mp2Frames = [];
      window.mp2Expected = [];
      const decode = p._decodeAudio.bind(p);
      let injected = false;
      p._decodeAudio = (frame, ticks) => {
        if (mode !== 'native' && !injected) {
          injected = true;
          decode({ ...frame, payload: frame.payload.subarray(0, 12) }, ticks);
          window.mp2AfterBad = p.aState;
        }
        window.mp2Expected.push(ticks);
        return decode(frame, ticks);
      };
      const push = p.asp.push.bind(p.asp);
      p.asp.push = (planes, options) => {
        window.mp2Frames.push([options.ticks, options.rate, planes.length, planes[0].length]);
        return push(planes, options);
      };
    }, mode);
    await page.locator('.hd-card[data-type="datv-video"] .ham-video-sound').click();
    const expectedBackend = mode === 'native' ? 'webcodecs' : 'software';
    await page.waitForFunction(expected => {
      const p = window.plutosat.players.get(0);
      return p?.stats().audio.decoder === expected && p.asp.stats().playing && p.level() > 0.05;
    }, expectedBackend);
    const before = await page.evaluate(() => window.plutosat.players.get(0).stats());
    await page.waitForTimeout(5000);
    const result = await page.evaluate(() => ({ stats: window.plutosat.players.get(0).stats(), level: window.plutosat.players.get(0).level(),
      frames: window.mp2Frames, expected: window.mp2Expected, afterBad: window.mp2AfterBad, support: window.plutosat.store.support }));
    assert.equal(result.stats.audio.decoder, expectedBackend);
    assert.ok(result.stats.video.shown - before.video.shown > 50, 'video continues with the software audio clock');
    assert.equal(result.stats.audio.underruns - before.audio.underruns, 0);
    assert.equal(result.stats.audio.drops - before.audio.drops, 0);
    assert.ok(result.frames.length > 100);
    if (mode !== 'native') {
      assert.notEqual(result.afterBad, 'unsupported', 'a malformed first MP2 frame must not disable sound');
      assert.ok(result.stats.errors >= 1, 'the malformed frame is counted');
    }
    for (let i = 0; i < result.frames.length; i++) {
      const [ticks, rate, channels, samples] = result.frames[i];
      assert.equal(rate, 48000); assert.equal(channels, 2); assert.equal(samples, 1152);
      assert.ok(result.expected.some(expected => Math.abs(expected - ticks) < 1), 'PCM keeps the unwrapped input PTS, including simulator timeline restarts');
    }
    assert.equal(result.support.audio.MP2, true);
    assert.equal(result.support.audioBackends.MP2, expectedBackend);
    assert.deepEqual(errors, []);
    console.log(`ok MP2 ${expectedBackend} playback (${mode}): ${result.frames.length} PCM frames, ${result.stats.video.shown - before.video.shown} video frames, no underruns/drops`);
    await context.close();
  }
} finally {
  await browser?.close();
  daemon.kill();
}
