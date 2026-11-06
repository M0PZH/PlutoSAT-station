// What the three panadapter cards (wideband spectrum, narrowband overview,
// receiver zoom) share on top of HamUI's Panadapter: the level control
// (levels.js), the channel strip only while the plan is in the received
// span.
import { AutoLevels, waterfallLevels, loadLevels, saveLevels, shiftRef, nextRange, snapRange, planOverlaps } from './levels.js';
import { el } from './util.js';

export const levelOptions = [
  { key: 'levelMode', type: 'select', label: 'Display levels', default: 'server', choices: [
    { value: 'server', label: 'Server defaults' }, { value: 'auto', label: 'Automatic' }, { value: 'manual', label: 'Manual' }] },
  { key: 'minDb', type: 'number', label: 'Spectrum minimum', min: -200, max: 39, step: 1, unit: 'dBFS', default: -110 },
  { key: 'maxDb', type: 'number', label: 'Spectrum maximum', min: -199, max: 40, step: 1, unit: 'dBFS', default: -40 },
  { key: 'dynamicRange', type: 'number', label: 'Spectrum dynamic range', min: 1, max: 240, step: 1, unit: 'dB', default: 70 },
  { key: 'wfMinDb', type: 'number', label: 'Waterfall minimum', min: -200, max: 39, step: 1, unit: 'dBFS', default: -103 },
  { key: 'wfRange', type: 'number', label: 'Waterfall dynamic range', min: 1, max: 240, step: 1, unit: 'dB', default: 55 },
  { key: 'wfMaxDb', type: 'number', label: 'Waterfall maximum', min: -199, max: 40, step: 1, unit: 'dBFS', default: -48 },
];

/** Persist the compact level buttons through the same widget settings. */
export function levelSettings(s) {
  if (s.auto) return { levelMode: 'auto' };
  const [wfMinDb, wfMaxDb] = waterfallLevels(s.ref - s.range, s.ref);
  return { levelMode: 'manual', minDb: s.ref - s.range, maxDb: s.ref,
    dynamicRange: s.range, wfMinDb, wfMaxDb, wfRange: wfMaxDb - wfMinDb };
}

export const channelOptions = [
  { key: 'occupancyMode', type: 'select', label: 'Channel detection', default: 'server', choices: [
    { value: 'server', label: 'Server defaults' }, { value: 'manual', label: 'Custom (this browser)' }] },
  { key: 'occupancyThreshold', type: 'number', label: 'Occupied threshold', min: 0, max: 60, step: 0.1, unit: 'dB', default: 3,
    help: 'Channel mean above the frame noise floor (20th percentile). Higher means fewer occupied channels.' },
  { key: 'occupancyHysteresis', type: 'number', label: 'Occupied hysteresis', min: 0, max: 30, step: 0.1, unit: 'dB', default: 2,
    help: 'An occupied channel becomes free below threshold minus hysteresis; 0 disables hysteresis.' },
];

const levelKeys = ['minDb', 'maxDb', 'dynamicRange', 'wfMinDb', 'wfMaxDb', 'wfRange'];
const occupancyKeys = ['occupancyThreshold', 'occupancyHysteresis'];
const serverKeys = { minDb: 'min_db', maxDb: 'max_db', wfMinDb: 'wf_min_db', wfMaxDb: 'wf_max_db',
  occupancyThreshold: 'occupancy_threshold_db', occupancyHysteresis: 'occupancy_hysteresis_db' };

/** Only saved user overrides shadow the live daemon defaults. */
export function withDisplayDefaults(widget, store) {
  return { ...widget, options: (widget.options || []).map(f => {
    if (!serverKeys[f.key] && !['dynamicRange', 'wfRange'].includes(f.key)) return f;
    return { ...f, default: size => {
      const d = store.state.spectrumCfg?.display;
      const value = f.key === 'dynamicRange' ? d?.max_db - d?.min_db
        : f.key === 'wfRange' ? d?.wf_max_db - d?.wf_min_db : d?.[serverKeys[f.key]];
      return Number.isFinite(value) ? value : typeof f.default === 'function' ? f.default(size) : f.default;
    } };
  }) };
}

// Normalise committed numeric edits, saving a complete local group so later
// server changes cannot partially alter a custom scale or detection setting.
export function reconcileLevels(ctx, next, prev) {
  if (!prev) return false;
  const patch = {};
  const levelEdit = levelKeys.some(k => next[k] !== prev[k]);
  if (next.levelMode === 'server' && prev.levelMode !== 'server' && !levelEdit) {
    for (const k of levelKeys) patch[k] = undefined;
  } else if (levelEdit || (next.levelMode === 'manual' && prev.levelMode !== 'manual')) {
    for (const k of levelKeys) patch[k] = next[k];
    if (next.dynamicRange !== prev.dynamicRange && next.minDb === prev.minDb && next.maxDb === prev.maxDb)
      patch.minDb = Math.max(-200, next.maxDb - next.dynamicRange);
    patch.minDb = Math.min(patch.minDb, patch.maxDb - 1);
    patch.dynamicRange = patch.maxDb - patch.minDb;
    if (next.wfRange !== prev.wfRange && next.wfMinDb === prev.wfMinDb && next.wfMaxDb === prev.wfMaxDb)
      patch.wfMinDb = Math.max(-200, next.wfMaxDb - next.wfRange);
    patch.wfMinDb = Math.min(patch.wfMinDb, patch.wfMaxDb - 1);
    patch.wfRange = patch.wfMaxDb - patch.wfMinDb;
    patch.levelMode = 'manual';
  }
  const occupancyEdit = occupancyKeys.some(k => next[k] !== prev[k]);
  if (next.occupancyMode === 'server' && prev.occupancyMode !== 'server' && !occupancyEdit) {
    for (const k of occupancyKeys) patch[k] = undefined;
  } else if (occupancyEdit || (next.occupancyMode === 'manual' && prev.occupancyMode !== 'manual')) {
    for (const k of occupancyKeys) patch[k] = next[k];
    patch.occupancyMode = 'manual';
  }
  if (!Object.keys(patch).length) return false;
  ctx.dashboard.setOptions(ctx.id, patch, { source: 'derived' });
  return true;
}

/**
 * The level control at the top right of the spectrum: a small button that
 * shows the scale in use ("Auto" or the reference level) and opens the
 * controls: Auto, the reference level (top of the scale, 5 dB steps) and
 * the range. The waterfall's colour map follows the spectrum's scale.
 * `defaults`: {ref, range} of the manual setting before the user picks one.
 * Returns {push(db), destroy()}; feed it every frame.
 */
export function levelControl(pan, { view, defaults, minRange = 50, store, options, onChange }) {
  let s = loadLevels(view, { auto: true, ...defaults });
  const auto = new AutoLevels({ minRange });
  let shown = null;
  let wf = null;
  let opts = options;
  let configKey = '';

  const btn = (cls, text, label, onclick) => el('button', { class: `ham-btn ham-btn-ghost ham-btn-sm ${cls}`, type: 'button', text, title: label, 'aria-label': label, onclick });
  const toggle = el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm ps-lv-toggle', type: 'button', 'aria-expanded': 'false', onclick: () => open(panel.hidden) });
  const autoBtn = btn('ps-lv-auto', 'Auto', 'Automatic level range', () => {
    if (s.auto) manual(0, 0); else set({ ...s, auto: true });
  });
  const down = btn('ps-lv-step', '▼', 'Reference level 5 dB lower', () => manual(-1, 0));
  const refEl = el('span', { class: 'ps-lv-ref', 'aria-live': 'polite' });
  const up = btn('ps-lv-step', '▲', 'Reference level 5 dB higher', () => manual(1, 0));
  const rangeBtn = btn('ps-lv-range', '', 'Range (click: wider, Shift + click: narrower)', (e) => manual(0, e.shiftKey ? -1 : 1));
  const panel = el('div', { class: 'ps-lv-panel', role: 'group', 'aria-label': 'Spectrum level range', hidden: true }, [autoBtn, down, refEl, up, rangeBtn]);
  const root = el('div', { class: 'ps-levels' }, [panel, toggle]);
  // the scope's gestures and keys stay off the buttons
  for (const ev of ['pointerdown', 'pointerup', 'pointermove', 'wheel', 'keydown', 'dblclick']) root.addEventListener(ev, (e) => { e.stopPropagation(); if (ev === 'keydown' && e.key === 'Escape') { open(false); toggle.focus(); } });
  pan.spectrum.el.append(root);
  // a press elsewhere closes the controls
  const outside = (e) => { if (!root.contains(e.target)) open(false); };
  function open(on) {
    panel.hidden = !on;
    toggle.setAttribute('aria-expanded', String(on));
    root.classList.toggle('is-open', on);
    if (on) document.addEventListener('pointerdown', outside, true); else document.removeEventListener('pointerdown', outside, true);
  }

  /** Manual from what is shown now, then `refSteps` (5 dB) and `rangeDir` (next / previous range). */
  function manual(refSteps, rangeDir) {
    const [b, t] = shown ?? [s.ref - s.range, s.ref];
    const base = s.auto ? { ref: t, range: snapRange(t - b) } : s;
    const range = rangeDir ? nextRange(base.range, rangeDir) : base.range;
    set({ auto: false, ref: shiftRef(base.ref, refSteps), range });
  }

  function set(next) {
    wf = null;
    s = next;
    saveLevels(view, s);
    if (s.auto) { auto.reset(); shown = null; } else apply([s.ref - s.range, s.ref]);
    render();
    if (onChange) onChange(s);
  }

  function apply(lv) {
    if (shown && lv[0] === shown[0] && lv[1] === shown[1]) return;
    shown = lv;
    pan.spectrum.setLevels(lv[0], lv[1]);
    pan.waterfall.setLevels(...(wf ?? waterfallLevels(lv[0], lv[1])));
    render();
  }

  function render() {
    autoBtn.setAttribute('aria-pressed', String(s.auto));
    const [b, t] = shown ?? [s.ref - s.range, s.ref];
    refEl.textContent = `${t}`;
    refEl.title = `Reference level ${t} dBFS (top of the scale)`;
    rangeBtn.textContent = `${t - b} dB`;
    toggle.textContent = s.auto ? 'Auto' : `${t} dB`;
    const what = s.auto ? `automatic, now ${b} to ${t} dBFS` : `reference ${t} dBFS, range ${t - b} dB`;
    toggle.title = `Level range: ${what}`;
    toggle.setAttribute('aria-label', `Level range: ${what}`);
  }

  function configure(o) {
    if (!o) return;
    opts = o;
    const server = store?.state.spectrumCfg?.display;
    const detection = o.occupancyMode === 'manual' ? o : null;
    pan.spectrum.setOccupancy({ thresholdDb: detection?.occupancyThreshold ?? server?.occupancy_threshold_db ?? 3,
      hysteresisDb: detection?.occupancyHysteresis ?? server?.occupancy_hysteresis_db ?? 2 });
    const d = o.levelMode === 'server' ? store?.state.spectrumCfg?.display : null;
    const key = JSON.stringify([o.levelMode, d, o.minDb, o.maxDb, o.wfMinDb, o.wfMaxDb]);
    if (key === configKey) return;
    configKey = key;
    const automatic = d ? d.auto : o.levelMode !== 'manual';
    wf = automatic ? null : d ? [d.wf_min_db, d.wf_max_db] : [o.wfMinDb, o.wfMaxDb];
    const bottom = d ? d.min_db : o.minDb, top = d ? d.max_db : o.maxDb;
    shown = null;
    s = { auto: automatic, ref: top, range: top - bottom };
    auto.reset();
    if (!automatic) apply([bottom, top]);
    render();
  }
  const off = store?.watch(['spectrumCfg'], () => { configure(opts); });
  configure(options);
  if (!s.auto) apply([s.ref - s.range, s.ref]);
  render();
  return {
    configure,
    push(db) {
      if (!s.auto) return;
      if (auto.push(db) || !shown) { const lv = auto.levels; if (lv) apply(lv); }
    },
    destroy() { off?.(); open(false); root.remove(); },
  };
}

/**
 * Show `plan` on the channel strip only while it has something in the data
 * range (with an RX LO or LNB LO elsewhere, an empty strip otherwise sat
 * between the trace and the frequency axis). Returns {on, check(enabled)}:
 * call check with each frame (cheap) and when the option changes; it
 * returns true when the strip appeared or went.
 */
export function planWhenInSpan(pan, plan) {
  pan.setChannels(plan);
  const norm = pan.spectrum.plan;
  let key = '';
  const p = {
    on: true,
    check(enabled = true) {
      const sp = pan.spectrum;
      const k = `${enabled}:${sp.dataStart}:${sp.dataSpan}`;
      if (k === key) return false;
      key = k;
      const want = !!enabled && planOverlaps(norm, sp.dataStart, sp.dataSpan);
      if (want === p.on) return false;
      p.on = want;
      pan.setChannels(want ? plan : null);
      return true;
    },
  };
  return p;
}
