// What the three panadapter cards (wideband spectrum, narrowband overview,
// receiver zoom) share on top of HamUI's Panadapter: the level control
// (levels.js), the channel strip only while the plan is in the received
// span, the waterfall's overlay kept to the rows that have data and the
// marker labels drawn over the dial.
import { AutoLevels, waterfallLevels, loadLevels, saveLevels, shiftRef, nextRange, snapRange, planOverlaps } from './levels.js';
import { el } from './util.js';

/**
 * The level control at the top right of the spectrum: a small button that
 * shows the scale in use ("Auto" or the reference level) and opens the
 * controls: Auto, the reference level (top of the scale, 5 dB steps) and
 * the range. The waterfall's colour map follows the spectrum's scale.
 * `defaults`: {ref, range} of the manual setting before the user picks one.
 * Returns {push(db), destroy()}; feed it every frame.
 */
export function levelControl(pan, { view, defaults, minRange = 50 }) {
  let s = loadLevels(view, { auto: true, ...defaults });
  const auto = new AutoLevels({ minRange });
  let shown = null;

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
    s = next;
    saveLevels(view, s);
    if (s.auto) { auto.reset(); shown = null; } else apply([s.ref - s.range, s.ref]);
    render();
  }

  function apply(lv) {
    if (shown && lv[0] === shown[0] && lv[1] === shown[1]) return;
    shown = lv;
    pan.spectrum.setLevels(lv[0], lv[1]);
    pan.waterfall.setLevels(...waterfallLevels(lv[0], lv[1]));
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

  if (!s.auto) apply([s.ref - s.range, s.ref]);
  render();
  return {
    push(db) {
      if (!s.auto) return;
      if (auto.push(db) || !shown) { const lv = auto.levels; if (lv) apply(lv); }
    },
    destroy() { open(false); root.remove(); },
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

/**
 * HamUI's scopes draw the marker labels ("You · USB", "user #7 · USB", a
 * selected FT8 decode) before the dial and the pointer line, which then ran
 * across the labels of receivers next to the dial. Draw the labels last.
 * (A workaround for ScopeBase.drawOverlay's order.)
 */
function labelsLast(scope) {
  if (!scope.drawsLabels) return;
  scope.drawsLabels = false;
  const draw = scope.drawOverlay;
  scope.drawOverlay = function (ctx, W, H, dpr, opts) {
    const r = draw.call(this, ctx, W, H, dpr, opts);
    if (this.markers.length) this._drawMarkerLabels(ctx, W, dpr);
    return r;
  };
}

/**
 * The waterfall draws its overlay (dial, passbands, markers, the selected
 * channel) only over the rows that have data: until its history has filled,
 * the lower part is empty and the highlights ran on below the picture.
 * (A workaround for HamUI's Waterfall.draw(), which passes the full height.)
 */
function clipWaterfallOverlay(wf) {
  const draw = wf.drawOverlay;
  wf.drawOverlay = function (ctx, W, H, dpr, opts) {
    const rows = this.options.rows, n = Math.min(rows, this.count || 0);
    return draw.call(this, ctx, W, n >= rows ? H : Math.round((H * n) / rows), dpr, opts);
  };
}

/** The two overlay workarounds above on a Panadapter's spectrum and waterfall. */
export function overlayFixes(pan) {
  labelsLast(pan.spectrum);
  labelsLast(pan.waterfall);
  clipWaterfallOverlay(pan.waterfall);
}
