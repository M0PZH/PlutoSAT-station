// The test pattern's clock code: the capture time (performance.now(), ms,
// modulo 2^20 = 17.5 minutes) as a strip of large black and white cells at
// the bottom of the picture, so that the page can read it back from the
// decoded preview (tx0 or the downlink) and measure glass-to-screen
// latency. Cells are big enough to survive 20 kbit/s at 320x180. Pure.
//
// Layout: [white][black] marker, 20 value bits (MSB first), 4 check bits
// (the sum of the value's five nibbles, mod 16): 26 cells, centred.

export const CODE_BITS = 20;
export const CODE_MOD = 1 << CODE_BITS;
const CHECK_BITS = 4;
const CELLS = 2 + CODE_BITS + CHECK_BITS;

const checksum = (v) => { let s = 0; for (let i = 0; i < CODE_BITS; i += 4) s += (v >>> i) & 15; return s & 15; };

/** The cells for value `v`: an array of 0/1, marker included. */
export function codeCells(v) {
  v = ((Math.round(v) % CODE_MOD) + CODE_MOD) % CODE_MOD;
  const out = [1, 0];
  for (let i = CODE_BITS - 1; i >= 0; i--) out.push((v >>> i) & 1);
  const c = checksum(v);
  for (let i = CHECK_BITS - 1; i >= 0; i--) out.push((c >>> i) & 1);
  return out;
}

/** Where the strip goes in a w x h picture: {x0, y, cell, height, cells}. */
export function codeLayout(w, h) {
  const cell = Math.max(4, Math.floor(w / (CELLS + 2)));
  const height = Math.max(8, Math.round(h * 0.075));
  return { x0: Math.floor((w - cell * CELLS) / 2), y: h - height - Math.max(2, Math.round(h * 0.02)), cell, height, cells: CELLS };
}

/**
 * Read the value back. `luma(x, y)` returns 0..255 at a pixel of the
 * picture (w x h, the size the code was drawn at or a scaled copy).
 * Returns the value, or null when the marker or the check does not fit.
 */
export function readCode(luma, w, h) {
  const L = codeLayout(w, h);
  const yc = L.y + L.height / 2;
  const sample = (i) => {
    const xc = L.x0 + (i + 0.5) * L.cell;
    // the middle third of the cell, three points
    let s = 0;
    for (const dx of [-L.cell / 6, 0, L.cell / 6]) s += luma(Math.round(xc + dx), Math.round(yc));
    return s / 3;
  };
  const white = sample(0), black = sample(1);
  if (!(white - black > 60)) return null;
  const thr = (white + black) / 2;
  let v = 0, c = 0;
  for (let i = 0; i < CODE_BITS; i++) v = (v << 1) | (sample(2 + i) > thr ? 1 : 0);
  for (let i = 0; i < CHECK_BITS; i++) c = (c << 1) | (sample(2 + CODE_BITS + i) > thr ? 1 : 0);
  v >>>= 0;
  return checksum(v) === c ? v : null;
}

/** Latency in ms from a code read at page time `nowMs` (the same clock as the capture). */
export function codeLatency(code, nowMs) {
  const n = ((Math.round(nowMs) % CODE_MOD) + CODE_MOD) % CODE_MOD;
  return (n - code + CODE_MOD) % CODE_MOD;
}

/** Running latency statistics (median / p90 / min / max of the last `n`). */
export class LatencyStats {
  constructor(n = 200) { this.n = n; this.v = []; this.count = 0; this.misses = 0; }
  add(ms) { this.v.push(ms); this.count++; if (this.v.length > this.n) this.v.shift(); }
  miss() { this.misses++; }
  summary() {
    if (!this.v.length) return null;
    const s = [...this.v].sort((a, b) => a - b);
    const q = (p) => s[Math.min(s.length - 1, Math.floor(p * s.length))];
    return { median: q(0.5), p90: q(0.9), min: s[0], max: s[s.length - 1], last: this.v[this.v.length - 1], count: this.count, misses: this.misses };
  }
  reset() { this.v = []; this.count = 0; this.misses = 0; }
}
