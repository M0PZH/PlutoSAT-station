// The transmit test pattern: colour bars, a moving bar (motion for the
// encoder), the callsign, the running clock as text and as the clock code
// (clockcode.js) for the latency measurement, and a white flash at every
// full second (the test tone beeps at the same moments).
import { codeCells, codeLayout } from './clockcode.js';

const BARS = ['#c0c0c0', '#c0c000', '#00c0c0', '#00c000', '#c000c0', '#c00000', '#0000c0'];

/**
 * Draw the pattern for page time `tMs` (performance.now()).
 * @param {CanvasRenderingContext2D} g
 */
export function drawPattern(g, w, h, tMs, { callsign = '', frame = 0, label = '' } = {}) {
  g.save();
  g.fillStyle = '#101010';
  g.fillRect(0, 0, w, h);
  // colour bars, the top 55 %
  const bh = Math.round(h * 0.55), bw = w / BARS.length;
  BARS.forEach((c, i) => { g.fillStyle = c; g.fillRect(Math.floor(i * bw), 0, Math.ceil(bw), bh); });
  // grey steps
  const sh = Math.round(h * 0.08);
  for (let i = 0; i < 8; i++) { const v = Math.round((i / 7) * 235 + 16); g.fillStyle = `rgb(${v},${v},${v})`; g.fillRect(Math.floor((i * w) / 8), bh, Math.ceil(w / 8), sh); }
  // a bar sweeping across once per 2 s (motion)
  const x = ((tMs % 2000) / 2000) * w;
  g.fillStyle = '#ffffff';
  g.fillRect(Math.floor(x), 0, Math.max(2, Math.round(w / 80)), bh);
  // the second flash (100 ms at every full second), top right
  const ms = ((tMs % 1000) + 1000) % 1000;
  const fs = Math.round(h * 0.12);
  g.fillStyle = ms < 100 ? '#ffffff' : '#202020';
  g.fillRect(w - fs - Math.round(w * 0.02), Math.round(h * 0.03), fs, fs);
  // text: callsign, clock, frame counter
  const ty = bh + sh;
  const lineH = Math.max(10, Math.round(h * 0.09));
  g.fillStyle = '#000000';
  g.fillRect(0, ty, w, h - ty);
  g.fillStyle = '#f0f0f0';
  g.textBaseline = 'top';
  g.font = `600 ${lineH}px ui-monospace, Menlo, Consolas, monospace`;
  const d = new Date(performance.timeOrigin + tMs);
  const clock = `${d.toISOString().slice(11, 23)}  t=${(tMs / 1000).toFixed(3)}`;
  g.fillText(clock, Math.round(w * 0.03), ty + Math.round(lineH * 0.25));
  g.font = `500 ${Math.round(lineH * 0.8)}px ui-sans-serif, system-ui, sans-serif`;
  g.fillText(`${callsign || 'PlutoSAT'}  ${label}  #${frame}`, Math.round(w * 0.03), ty + Math.round(lineH * 1.35));
  // the clock code
  const L = codeLayout(w, h);
  g.fillStyle = '#000000';
  g.fillRect(L.x0 - L.cell, L.y - 2, L.cell * (L.cells + 2), L.height + 4);
  codeCells(tMs).forEach((b, i) => {
    g.fillStyle = b ? '#ffffff' : '#000000';
    g.fillRect(L.x0 + i * L.cell, L.y, L.cell, L.height);
  });
  g.restore();
}

/** Whether the test tone beeps at page time `tMs`: 100 ms at every full second (with the flash). */
export const beepAt = (tMs) => (((tMs % 1000) + 1000) % 1000) < 100;
