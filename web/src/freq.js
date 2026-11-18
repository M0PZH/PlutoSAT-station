// Frequency plan and receiver parameter helpers. Pure functions.
//
// Downlink (what the band plan shows, e.g. 10491.5 MHz) = IF + LNB LO.
// The AD9363 is tuned to the IF (rx_lo_hz, e.g. 744.5 MHz); a receive slot
// is placed at offset_hz relative to it. So
//   offset_hz = downlink - LNB LO - rx_lo_hz.
// The LNB LO comes from the daemon (radio.lnb_lo_hz, protocol 1.1); a
// browser setting (default 9750 MHz) stands in for daemons that send none.

export const DEFAULT_LNB_LO = 9750e6;

export const downlinkOf = (ifHz, lnbLo = DEFAULT_LNB_LO) => ifHz + lnbLo;
export const ifOf = (downlinkHz, lnbLo = DEFAULT_LNB_LO) => downlinkHz - lnbLo;
export const offsetFor = (downlinkHz, rxLoHz, lnbLo = DEFAULT_LNB_LO) => downlinkHz - lnbLo - rxLoHz;
export const downlinkOfSlot = (offsetHz, rxLoHz, lnbLo = DEFAULT_LNB_LO) => rxLoHz + offsetHz + lnbLo;

/**
 * The standard QO-100 DATV symbol rates (S/s), as QO-100 transmitters name
 * them: integer kS (33000, not 33333). The daemon runs each at the exact rate
 * of the nearest decimation of 12 MS/s (within 0.5 %) and reports that rate
 * in the slot status (`sym_rate`; the configured one in `sym_rate_config`).
 * The settings offer only these (no free entry).
 */
export const SYM_RATE_PRESETS = [33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000, 2000000];

export function formatSymRate(sr) {
  if (sr == null || !Number.isFinite(sr)) return '—';
  if (sr >= 1e6) return `${+(sr / 1e6).toFixed(3)} MS/s`;
  return `${+(sr / 1e3).toFixed(2)} kS/s`;
}

/** The short preset label: 33000 -> "33 kS", 1500000 -> "1.5 MS". */
export function symRateLabel(sr) {
  if (sr == null || !Number.isFinite(sr)) return '—';
  return sr >= 1e6 ? `${+(sr / 1e6).toFixed(3)} MS` : `${+(sr / 1e3).toFixed(3)} kS`;
}

/**
 * Whether the receiver can run at `sr` (api.md 2: the ADC rate divided by
 * 2 x sym_rate must be within 0.5 % of an integer decimation 1..1024, and
 * within /api/info sym_rate min..max).
 * @param {number} sr
 * @param {{adc_rate_hz?:number, sym_rate?:{min:number, max:number}}} info  /api/info
 * @returns {{ok:boolean, reason?:string, nearest?:number, decimation?:number}}
 */
export function checkSymRate(sr, info = {}) {
  const adc = info.adc_rate_hz ?? 12e6;
  const min = info.sym_rate?.min ?? adc / 2048, max = info.sym_rate?.max ?? adc / 2;
  if (!Number.isFinite(sr) || sr <= 0) return { ok: false, reason: 'not a number' };
  const d = adc / (2 * sr);
  const dr = Math.min(1024, Math.max(1, Math.round(d)));
  const nearest = adc / (2 * dr);
  if (sr < min) return { ok: false, reason: `below ${formatSymRate(min)}`, nearest: min };
  if (sr > max) return { ok: false, reason: `above ${formatSymRate(max)}`, nearest: max };
  if (Math.abs(d - dr) / dr > 0.005) return { ok: false, reason: `not ${adc / 2e6} MS/s divided by an integer; nearest ${formatSymRate(nearest)}`, nearest, decimation: dr };
  return { ok: true, decimation: dr, nearest };
}

/**
 * Whether slot `n` can run at `sr` (S/s) next to the other receive slot
 * (api.md 2, protocol 1.6: RX core 2.0's two slots share the front end;
 * both symbol rates together at most `info.sym_rate.total_max`, 2.28 MS/s).
 * `others`: the other slots' status messages (only running ones count, at
 * the exact rate they run).
 * @param {number} sr
 * @param {Array<{slot:number, running?:boolean, sym_rate?:number}|null|undefined>} others
 * @param {{sym_rate?:{total_max?:number}}} info  /api/info
 * @returns {{ok:boolean, reason?:string, other?:number, total?:number}}
 */
export function checkSymRateTotal(sr, others, info = {}) {
  const max = info.sym_rate?.total_max;
  const run = (others || []).filter((s) => s?.running && Number.isFinite(s.sym_rate));
  if (!max || !run.length || !Number.isFinite(sr)) return { ok: true };
  const other = run.reduce((a, s) => a + s.sym_rate, 0);
  const total = sr + other;
  if (total <= max) return { ok: true, other, total };
  const names = run.map((s) => `RX ${s.slot} at ${formatSymRate(s.sym_rate)}`).join(', ');
  return { ok: false, other, total, reason: `with ${names} running, together ${formatSymRate(total)}: above the receiver's ${formatSymRate(max)} for both slots` };
}

/** Why receive slot `n` is not available (api.md 2: rx1 needs RX core 2.0). */
export function unavailableReason(n, info = {}) {
  const c = info.rx_core;
  if (n >= 1 && c && c.slots < 2) return `Receive slot ${n} needs the two-slot receiver (RX core 2.0); this bitstream has RX core ${c.version}.`;
  return `Receive slot ${n} is not available in this bitstream.`;
}

/** Markers of the receive slots other than `n` that run (dim, labelled "RX k"). */
export function otherSlotMarkers(state, n) {
  const r = state.radio, out = [];
  if (!r) return out;
  for (const k of [0, 1]) {
    const s = state[`rx${k}`];
    if (k === n || !s?.available || !s.running || !s.config) continue;
    const c = s.config;
    const bw = c.sym_rate * (1 + (c.rolloff ?? 0.35));
    out.push({ hz: downlinkOfSlot(c.offset_hz, r.rx_lo_hz, state.lnbLo), passband: [-bw / 2, bw / 2], label: `RX ${k}`, dim: true });
  }
  return out;
}

/** 'qpsk2/3' -> 'QPSK 2/3' (HamUI dvbs2 names); 'auto' and null pass through. */
export function modcodLabel(m) {
  if (!m || m === 'auto') return m;
  const r = /^([a-z0-9]+?)(\d+\/\d+)$/i.exec(m);
  return r ? `${r[1].toUpperCase()} ${r[2]}` : m.toUpperCase();
}

/** The MODCOD with the frame size: 'QPSK 1/2', '8PSK 2/3 short' (protocol 1.14). */
export function codeLabel(m, short) {
  const l = modcodLabel(m);
  return l && short && m !== 'auto' ? `${l} short` : l;
}

/** Whether a MODCOD has a short-FECFRAME code (EN 302 307-1 Table 5b: no 9/10). */
export function hasShort(m) {
  return !!m && m !== 'auto' && !/9\/10$/.test(m);
}

/**
 * Extra Es/N0 a short FECFRAME needs over the normal-frame QEF figure:
 * ETSI EN 302 307 V1.3.1 (2012-11) clause 6, the text above Table 13 ("For
 * short FECFRAMEs an additional degradation of 0,2 dB to 0,3 dB has to be
 * taken into account"); the upper end, to be safe.
 */
export const SHORT_QEF_DB = 0.3;

/**
 * The QEF entry of a code for the MER bar: HamUI's table (EN 302 307 Table
 * 13, ideal Es/N0 for normal FECFRAMEs, QPSK and 8PSK included) via
 * `getModcod`, plus SHORT_QEF_DB for short frames; null if unknown.
 */
export function qefModcod(getModcod, m, short) {
  const x = m ? getModcod(modcodLabel(m)) : null;
  if (!x) return null;
  return short ? { ...x, name: `${x.name} short`, esn0: x.esn0 + SHORT_QEF_DB } : x;
}

/**
 * One line for a slot's MODCOD auto search (`rx.status` `scan`, api.md 4):
 * the PLS header search (pilots off / on, protocol 1.9), a PLS hint being
 * tried, or the MODCOD sweep (no PLS decoder, or its fallback); the last
 * PLS decode heard while searching.
 */
export function scanText(sc) {
  if (!sc) return '';
  const f1 = (x) => (Number.isFinite(x) ? x.toFixed(1) : '—');
  const time = `${f1(sc.elapsed_s)} / ${f1(sc.dwell_s)} s`;
  const pil = (p) => `pilots ${p ? 'on' : 'off'}`;
  let t;
  if (sc.detected) t = `PLS hint: trying ${codeLabel(sc.modcod, sc.short)}, ${pil(sc.pilots)} · ${time}`;
  else if (sc.mode === 'headers') {
    t = `Searching PLS headers (pilots on/off): ${pil(sc.pilots)} · ${time}`;
    if (sc.quiet_passes > 0 && sc.sweep_after > 0) t += ` · no header ${sc.quiet_passes}/${sc.sweep_after}`;
  } else {
    const step = `${codeLabel(sc.modcod, sc.short)}, ${pil(sc.pilots)} (${sc.index + 1}/${sc.count}, pass ${sc.pass}) · ${time}`;
    t = sc.pls && sc.mode === 'sweep' ? `No usable PLS header: sweeping MODCODs, ${step}` : `Trying ${step}`;
  }
  const d = sc.last_decode;
  if (d) {
    const code = `${codeLabel(d.modcod, d.short)}, ${pil(d.pilots)}`;
    t += ` · last PLS: ${code} ×${d.run}${d.supported ? '' : ' (not supported)'}, ${f1(d.age_s)} s ago`;
  } else if (sc.unsupported) t += ` · PLS: ${sc.unsupported} (not supported)`;
  return t;
}

/** Whether a downlink frequency lies inside the captured IF span (|offset| < adc/2, minus a margin for the signal width). */
export function inSpan(downlinkHz, width, rxLoHz, lnbLo, adcRate = 12e6) {
  const off = offsetFor(downlinkHz, rxLoHz, lnbLo);
  return Math.abs(off) + width / 2 <= adcRate / 2;
}

export function formatMHz(hz, decimals = 3) {
  return hz == null || !Number.isFinite(hz) ? '—' : (hz / 1e6).toFixed(decimals);
}

/** "+1.25 kHz" style signed frequency. */
export function formatOffset(hz) {
  if (hz == null || !Number.isFinite(hz)) return '—';
  const a = Math.abs(hz), s = hz < 0 ? '−' : '+';
  return a >= 1e6 ? `${s}${(a / 1e6).toFixed(3)} MHz` : a >= 1e3 ? `${s}${(a / 1e3).toFixed(2)} kHz` : `${s}${a.toFixed(0)} Hz`;
}

export function formatBitrate(bps) {
  if (bps == null || !Number.isFinite(bps)) return '—';
  return bps >= 1e6 ? `${(bps / 1e6).toFixed(2)} Mbit/s` : `${(bps / 1e3).toFixed(0)} kbit/s`;
}

export function formatBer(v) {
  if (v == null || !Number.isFinite(v)) return '—';
  if (v === 0) return '0';
  return v.toExponential(1);
}
