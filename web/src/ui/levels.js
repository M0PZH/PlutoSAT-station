// dB ranges of the spectrum views (wideband spectrum, narrowband overview,
// receiver zoom): automatic (from the noise floor and the strongest signal
// of the recent frames) or manual (a reference level at the top and a
// range), per view, kept in this browser. The waterfall's colour map
// follows the spectrum's range. No DOM here (unit-tested); scope.js has the
// control.

const KEY = 'plutosat-levels';
export const RANGES = [30, 40, 50, 60, 70, 80, 100, 120];
export const REF_STEP = 5;
const REF_MIN = -160, REF_MAX = 20;

/** The waterfall's colour range for a spectrum range: noise near the bottom of the map, strong signals near the top. */
export function waterfallLevels(bottom, top) {
  const r = top - bottom;
  return [Math.round(bottom + 0.1 * r), Math.round(top - 0.12 * r)];
}

/**
 * Noise floor (20th percentile, from at most ~512 strided samples) and the
 * strongest bin of one frame (dB values).
 */
export function frameStats(db, scratch = null) {
  const n = db.length;
  if (!n) return null;
  const step = Math.max(1, Math.floor(n / 512));
  const m = Math.ceil(n / step);
  const s = scratch && scratch.length === m ? scratch : new Float32Array(m);
  let peak = -Infinity;
  for (let i = 0, j = 0; i < n; i++) {
    const v = db[i];
    if (v > peak) peak = v;
    if (i % step === 0) s[j++] = v;
  }
  s.sort();
  return { floor: s[Math.floor(m * 0.2)], peak, scratch: s };
}

/**
 * Follows the frames and proposes the spectrum range [bottom, top] in 5 dB
 * steps: the bottom 10 dB under the noise floor, the top above the
 * strongest signal (at once when a signal rises, after it has fallen 8 dB),
 * at least `minRange` dB. Changes only in steps (the waterfall repaints its
 * history on a change).
 */
export class AutoLevels {
  constructor({ minRange = 50, decayDbPerS = 3 } = {}) {
    this.minRange = minRange;
    this.decay = decayDbPerS;
    this.reset();
  }

  reset() { this.floor = null; this.peak = null; this.top = null; this.bottom = null; this.t = null; this._s = null; }

  /** One frame (`now` in ms); returns true when [bottom, top] changed. */
  push(db, now = performance.now()) {
    const st = frameStats(db, this._s);
    if (!st || !Number.isFinite(st.floor) || !Number.isFinite(st.peak)) return false;
    this._s = st.scratch;
    const dt = this.t == null ? 0 : Math.min(1, Math.max(0, (now - this.t) / 1000));
    this.t = now;
    this.floor = this.floor == null ? st.floor : this.floor + (st.floor - this.floor) * Math.min(1, dt * 2);
    this.peak = this.peak == null || st.peak > this.peak ? st.peak : Math.max(st.peak, this.peak - this.decay * dt);
    const wantBottom = this.floor - 10;
    const wantTop = Math.max(this.peak + 5, wantBottom + this.minRange);
    const prev = [this.bottom, this.top];
    if (this.bottom == null || Math.abs(wantBottom - this.bottom) > 5) this.bottom = Math.floor(wantBottom / 5) * 5;
    if (this.top == null || wantTop > this.top || wantTop < this.top - 8) this.top = Math.ceil(wantTop / 5) * 5;
    if (this.top - this.bottom < this.minRange) this.top = this.bottom + Math.ceil(this.minRange / 5) * 5;
    return prev[0] !== this.bottom || prev[1] !== this.top;
  }

  get levels() { return this.top == null ? null : [this.bottom, this.top]; }
}

/** The nearest offered range. */
export function snapRange(r) {
  return RANGES.reduce((a, b) => (Math.abs(b - r) < Math.abs(a - r) ? b : a));
}

/** A view's setting {auto, ref, range} (`defaults` for what is not stored). */
export function loadLevels(view, defaults, storage = globalThis.localStorage) {
  let all = {};
  try { all = JSON.parse(storage?.getItem(KEY) ?? '{}') || {}; } catch { all = {}; }
  const s = all[view] || {};
  return {
    auto: typeof s.auto === 'boolean' ? s.auto : defaults.auto ?? true,
    ref: Number.isFinite(s.ref) ? Math.min(REF_MAX, Math.max(REF_MIN, s.ref)) : defaults.ref,
    range: RANGES.includes(s.range) ? s.range : snapRange(defaults.range),
  };
}

export function saveLevels(view, s, storage = globalThis.localStorage) {
  try {
    const all = JSON.parse(storage?.getItem(KEY) ?? '{}') || {};
    all[view] = { auto: !!s.auto, ref: s.ref, range: s.range };
    storage?.setItem(KEY, JSON.stringify(all));
  } catch { /* private mode, storage full or blocked */ }
}

/** Shift the reference level by `steps` (of 5 dB), within -160..+20 dBFS. */
export function shiftRef(ref, steps) {
  return Math.min(REF_MAX, Math.max(REF_MIN, Math.round((ref + steps * REF_STEP) / REF_STEP) * REF_STEP));
}

/** The next offered range (`dir` +1 wider, -1 narrower; wraps). */
export function nextRange(range, dir = 1) {
  const i = RANGES.indexOf(snapRange(range));
  return RANGES[(i + dir + RANGES.length) % RANGES.length];
}

/** Does the (normalized HamUI) channel plan have anything in [start, start + span]? */
export function planOverlaps(plan, start, span) {
  if (!plan) return false;
  const end = start + span;
  return plan.all.some((c) => c.hz + c.width / 2 > start && c.hz - c.width / 2 < end)
    || plan.regions.some((r) => r.to > start && r.from < end);
}
