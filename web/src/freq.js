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

/** 'qpsk2/3' -> 'QPSK 2/3' (HamUI dvbs2 names); 'auto' and null pass through. */
export function modcodLabel(m) {
  if (!m || m === 'auto') return m;
  const r = /^([a-z0-9]+?)(\d+\/\d+)$/i.exec(m);
  return r ? `${r[1].toUpperCase()} ${r[2]}` : m.toUpperCase();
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
