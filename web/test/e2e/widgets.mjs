// Widget scrolling, card height (corner drag, Shift + arrows, the old options._height migrated), numeric levels, playback buffer and touch hover.
// Build first, then: node test/e2e/widgets.mjs [daemon path] [AV1/Opus TS path]
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { createServer } from 'node:net';
const dir = mkdtempSync(join(tmpdir(), 'plutosat-widgets-'));
const listener = createServer();
await new Promise(r => listener.listen(0, '127.0.0.1', r));
const port = listener.address().port;
await new Promise(r => listener.close(r));
const url = `http://127.0.0.1:${port}`;
writeFileSync(join(dir, 'sim.toml'), `[http]\nlisten = "127.0.0.1:${port}"\nweb_root = "${resolve('dist')}"\n[auth]\nuser_password = "user"\nadmin_password = "admin"\n[hardware]\nmode = "sim"\n${process.argv[3] ? `sim_ts = "${resolve(process.argv[3])}"` : ''}\n[rx0]\nauto_start = true\nsym_rate = 333333\n[spectrum.display]\nauto = false\nmin_db = -123\nmax_db = -33\nwf_min_db = -117\nwf_max_db = -45\noccupancy_threshold_db = 7.0\noccupancy_hysteresis_db = 2.5\n`);
const daemon = spawn(resolve(process.argv[2] ?? '../rust/target/release/plutosatd'), ['-c', join(dir, 'sim.toml'), '--sim'], { stdio: 'ignore' });
let browser;
try {
  for (let i = 0; i < 100; i++) {
    try { await fetch(`${url}/api/info`); break; } catch { await new Promise(r => setTimeout(r, 100)); }
  }
  browser = await chromium.launch({ headless: true, args: ['--disable-gpu', '--autoplay-policy=no-user-gesture-required'] });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 }, hasTouch: true });
  page.setDefaultTimeout(15000);
  page.setDefaultNavigationTimeout(15000);
  await page.addInitScript(() => {
    const key = 'plutosat-layout-wide';
    if (!localStorage.getItem(key)) localStorage.setItem(key, JSON.stringify({ version: 1, items:
      [['datv-spectrum', 'XL'], ['datv-video', 'L'], ['datv-status', 'L'], ['datv-control', 'L'], ['datv-constellation', 'S'], ['events', 'S'], ['radio', 'M']]
        .map(([type, size], i) => ({ id: `legacy-${i}`, type, size })) }));
  });
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto(url);
  await page.locator('.ps-login input[type=password]').fill('admin');
  await page.locator('.ps-login button[type=submit]').click();
  await page.waitForFunction(() => window.plutosat?.state.spectrumCfg?.display);
  const card = type => page.locator(`.hd-card[data-type="${type}"]`);
  assert.equal(await card('datv-channel-level').count(), 1, 'existing layouts gain one channel indicator');
  await page.waitForFunction(() => {
    const meter = document.querySelector('[data-type="datv-channel-level"] .ham-meter');
    return meter?.getAttribute('aria-valuenow') != null && meter.textContent.includes('dBFS peak/bin');
  });
  await card('datv-channel-level').getByRole('button', { name: 'Reset peak' }).click();
  await page.evaluate(() => window.plutosat.store.set({ conn: { state: 'closed' } }));
  assert.equal(await card('datv-channel-level').locator('.ham-meter').evaluate(n => n.classList.contains('is-off')), true);
  await page.evaluate(() => window.plutosat.store.set({ conn: { state: 'open' } }));
  await page.waitForFunction(() => !document.querySelector('[data-type="datv-channel-level"] .ham-meter')?.classList.contains('is-off'));
  console.log('ok selected-channel dBFS meter, peak reset and connection recovery');
  const edit = page.locator('[data-act=edit]');
  await edit.click();
  // drag the receiver settings card's bottom-right corner up to one cell (two rows)
  await card('datv-control').scrollIntoViewIfNeeded();
  const unit = await page.evaluate(() => {
    const cs = getComputedStyle(document.querySelector('.hd-board'));
    return parseFloat(cs.gridAutoRows) + (parseFloat(cs.rowGap) || 0);
  });
  const rowsOf = node => Math.round((node.getBoundingClientRect().height + parseFloat(getComputedStyle(node.parentElement).rowGap || 0))
    / (parseFloat(getComputedStyle(node.parentElement).gridAutoRows) + parseFloat(getComputedStyle(node.parentElement).rowGap || 0)));
  const corner = await card('datv-control').locator('.hd-resize').boundingBox();
  const cx = corner.x + corner.width / 2, cy = corner.y + corner.height / 2;
  const rows0 = await card('datv-control').evaluate(rowsOf);
  await page.mouse.move(cx, cy);
  await page.mouse.down();
  for (let i = 1; i <= 8; i++) await page.mouse.move(cx, cy - (rows0 - 2) * unit * i / 8);
  await page.mouse.up();
  assert.equal(await card('datv-control').evaluate(rowsOf), 2, 'corner drag sets the card height');
  await edit.click();
  await card('datv-control').scrollIntoViewIfNeeded();
  const scrolling = await card('datv-control').evaluate(async node => {
    const form = node.querySelector('.ps-form');
    const candidates = [form, node.querySelector('.hd-card-body')];
    const scroller = candidates.find(e => e.scrollHeight > e.clientHeight + 10);
    if (!scroller) return { error: 'form does not scroll' };
    scroller.scrollTop = scroller.scrollHeight;
    const samples = [];
    for (let i = 0; i < 90; i++) {
      await new Promise(r => setTimeout(r, 20));
      const b = node.querySelector('.ps-form-actions').getBoundingClientRect();
      samples.push([scroller.scrollTop, b.top, b.height]);
    }
    return { samples, overflow: scroller.scrollHeight - scroller.clientHeight };
  });
  assert.ok(!scrolling.error, scrolling.error);
  for (let col = 0; col < 3; col++) assert.ok(Math.max(...scrolling.samples.map(s => s[col])) - Math.min(...scrolling.samples.map(s => s[col])) < 1, 'scroll/buttons stay stable under live status updates');
  assert.ok(scrolling.samples[0][2] >= 24, 'action row retains usable button height');
  console.log('ok scroll position and buttons stay stable');
  await edit.click();
  await card('datv-spectrum').locator('.hd-card-options').click();
  assert.equal(await page.getByLabel('Spectrum minimum', { exact: true }).inputValue(), '-123');
  assert.equal(await page.getByLabel('Spectrum dynamic range', { exact: true }).inputValue(), '90');
  assert.equal(await page.getByLabel('Occupied threshold', { exact: true }).inputValue(), '7');
  assert.equal(await page.getByLabel('Occupied hysteresis', { exact: true }).inputValue(), '2.5');
  await page.getByLabel('Occupied threshold', { exact: true }).fill('9');
  await page.getByLabel('Occupied threshold', { exact: true }).press('Tab');
  await page.getByLabel('Occupied hysteresis', { exact: true }).fill('4');
  await page.getByLabel('Occupied hysteresis', { exact: true }).press('Tab');
  await page.getByLabel('Spectrum dynamic range', { exact: true }).fill('95');
  await page.getByLabel('Spectrum dynamic range', { exact: true }).press('Tab');
  assert.equal(await page.getByLabel('Spectrum minimum', { exact: true }).inputValue(), '-128');
  assert.equal(await page.getByLabel('Display levels', { exact: true }).inputValue(), 'manual');
  await page.locator('.hd-options [data-ham-close]').first().click();
  // Shift + arrow keys: the spectrum card (XL, 4 rows) three half cells taller
  await card('datv-spectrum').focus();
  for (let i = 0; i < 3; i++) await card('datv-spectrum').press('Shift+ArrowDown');
  assert.equal(await card('datv-spectrum').evaluate(n => n.style.gridRow), 'span 7');
  await card('datv-video').locator('.hd-card-options').click();
  assert.equal(await page.getByLabel('Buffering', { exact: true }).inputValue(), 'auto');
  await page.getByLabel('Buffering', { exact: true }).selectOption('custom');
  await page.getByLabel('Playback buffer', { exact: true }).fill('2000');
  await page.getByLabel('Playback buffer', { exact: true }).press('Tab');
  await page.waitForFunction(() => { const p = window.plutosat.players.get(0); return p?.audioTarget === 2 && p.asp.minTarget === 2 && p.arrival.target === 2; });
  await page.locator('.hd-options [data-ham-close]').first().click();
  await edit.click();
  await page.waitForFunction(() => JSON.parse(localStorage.getItem('plutosat-layout-wide') || '{}').items?.some(c => c.options?.audioTarget === 2000));
  await page.reload();
  await page.waitForFunction(() => window.plutosat?.players.get(0)?.audioTarget === 2);
  assert.equal(await card('datv-spectrum').evaluate(n => n.style.gridRow), 'span 7');
  assert.equal(await page.evaluate(() => window.plutosat.players.get(0).asp.adaptive), false);
  // the height is the layout item's `h`; the earlier `options._height` is moved there on load
  assert.deepEqual(await page.evaluate(() => {
    const c = JSON.parse(localStorage.getItem('plutosat-layout-wide')).items.find(c => c.type === 'datv-spectrum');
    return [c.h, '_height' in (c.options ?? {})];
  }), [7, false]);
  await page.evaluate(() => {
    const layout = JSON.parse(localStorage.getItem('plutosat-layout-wide'));
    const c = layout.items.find(c => c.type === 'datv-spectrum');
    delete c.h;
    c.options = { ...c.options, _height: 6 };
    localStorage.setItem('plutosat-layout-wide', JSON.stringify(layout));
  });
  await page.reload();
  await page.waitForFunction(() => window.plutosat?.players.get(0)?.audioTarget === 2);
  assert.equal(await card('datv-spectrum').evaluate(n => n.style.gridRow), 'span 6', 'a saved options._height becomes the card height');
  await edit.click();
  await card('datv-spectrum').focus();
  await card('datv-spectrum').press('Shift+ArrowDown');
  await edit.click();
  await page.waitForFunction(() => {
    const c = JSON.parse(localStorage.getItem('plutosat-layout-wide')).items.find(c => c.type === 'datv-spectrum');
    return c.h === 7 && !('_height' in (c.options ?? {}));
  });
  await edit.click();
  await card('datv-video').locator('.hd-card-options').click();
  await page.getByLabel('Buffering', { exact: true }).selectOption('auto');
  await page.waitForFunction(() => {
    const p = window.plutosat.players.get(0);
    return p.bufferMode === 'auto' && p.asp.adaptive && p.asp.minTarget === 0.12 && p.arrival.target === 0.12;
  });
  await page.getByLabel('Buffering', { exact: true }).selectOption('custom');
  await page.waitForFunction(() => {
    const p = window.plutosat.players.get(0);
    return p.bufferMode === 'custom' && !p.asp.adaptive && p.asp.effTarget === 2;
  });
  await page.locator('.hd-options [data-ham-close]').first().click();
  await edit.click();
  assert.equal(await card('datv-channel-level').count(), 1);
  console.log('ok numeric ranges, playback buffer and independent height persist');
  await page.evaluate(async () => {
    const res = await fetch('/api/spectrum', { method: 'PUT', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ display: { min_db: -155, max_db: -15, occupancy_threshold_db: 11 } }) });
    if (!res.ok) throw new Error('cannot update server defaults');
  });
  await page.waitForFunction(() => window.plutosat.state.spectrumCfg.display.max_db === -15);
  assert.deepEqual(await page.evaluate(() => {
    const p = document.querySelector('.ps-pan').psPan;
    return [p.spectrum.options.minDb, p.spectrum.options.maxDb, p.spectrum.options.occupancyDb];
  }), [-128, -33, 9], 'complete custom groups survive server changes');
  // Switch back to server defaults, then change them over the admin API.
  await edit.click();
  await card('datv-spectrum').locator('.hd-card-options').click();
  await page.getByLabel('Display levels', { exact: true }).selectOption('server');
  await page.locator('.hd-options [data-ham-close]').first().click();
  await edit.click();
  const status = await page.evaluate(async () => (await fetch('/api/spectrum', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ display: { auto: false, min_db: -140, max_db: -20, wf_min_db: -130, wf_max_db: -35, occupancy_threshold_db: 12, occupancy_hysteresis_db: 3 } }) })).status);
  assert.equal(status, 200);
  await page.waitForFunction(() => { const p = document.querySelector('.ps-pan').psPan; return p.spectrum.options.minDb === -140 && p.waterfall.options.maxDb === -35; });
  assert.equal(await page.evaluate(() => document.querySelector('.ps-pan').psPan.spectrum.options.occupancyDb), 9);
  assert.equal(await page.evaluate(() => document.querySelector('.ps-pan').psPan.spectrum.options.occupancyHysteresisDb), 4);
  await edit.click();
  await card('datv-spectrum').locator('.hd-card-options').click();
  assert.equal(await page.getByLabel('Spectrum minimum', { exact: true }).inputValue(), '-140');
  assert.equal(await page.getByLabel('Spectrum dynamic range', { exact: true }).inputValue(), '120');
  assert.equal(await page.getByLabel('Occupied threshold', { exact: true }).inputValue(), '9');
  await page.getByLabel('Channel detection', { exact: true }).selectOption('server');
  assert.equal(await page.getByLabel('Occupied threshold', { exact: true }).inputValue(), '12');
  assert.equal(await page.getByLabel('Occupied hysteresis', { exact: true }).inputValue(), '3');
  await page.locator('.hd-options [data-ham-close]').first().click();
  await edit.click();
  await page.waitForFunction(() => {
    const c = JSON.parse(localStorage.getItem('plutosat-layout-wide') || '{}').items?.find(c => c.type === 'datv-spectrum');
    return c?.options?.occupancyMode === 'server' && !('occupancyThreshold' in c.options) && !('minDb' in c.options);
  });
  await page.reload();
  await page.waitForFunction(() => document.querySelector('.ps-pan')?.psPan?.spectrum.options.occupancyDb === 12);
  await edit.click();
  await card('datv-spectrum').locator('.hd-card-options').click();
  await page.getByLabel('Spectrum minimum', { exact: true }).fill('-150');
  await page.getByLabel('Spectrum minimum', { exact: true }).press('Tab');
  await page.getByLabel('Occupied threshold', { exact: true }).fill('8');
  await page.getByLabel('Occupied threshold', { exact: true }).press('Tab');
  await page.locator('.hd-options [data-act=opt-reset]').click();
  assert.equal(await page.getByLabel('Display levels', { exact: true }).inputValue(), 'server');
  assert.equal(await page.getByLabel('Spectrum minimum', { exact: true }).inputValue(), '-140');
  assert.equal(await page.getByLabel('Channel detection', { exact: true }).inputValue(), 'server');
  assert.equal(await page.getByLabel('Occupied threshold', { exact: true }).inputValue(), '12');
  await page.locator('.hd-options [data-ham-close]').first().click();
  await edit.click();
  console.log('ok live server defaults, independent local overrides and reset persist');
  for (const selector of ['.ham-spectrum', '.ham-waterfall']) {
    const scope = card('datv-spectrum').locator(selector);
    await scope.scrollIntoViewIfNeeded();
    const box = await scope.boundingBox();
    await page.mouse.move(box.x + 180, box.y + 40);
    assert.ok(await scope.evaluate(n => n.classList.contains('is-hover')));
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: box.x + 180, y: box.y + 40 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: box.x + 240, y: box.y + 60 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    assert.equal(await scope.evaluate(n => n.classList.contains('is-hover')), false);
    assert.equal(await scope.evaluate((n, selector) => n.closest('.ps-pan').psPan[selector === '.ham-spectrum' ? 'spectrum' : 'waterfall'].hoverX, selector), -1);
  }
  console.log('ok touch clears hover while mouse retains its readout');
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  daemon.kill();
}
