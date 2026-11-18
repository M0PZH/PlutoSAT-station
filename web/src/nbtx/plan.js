// Narrowband transmit helpers (pure; node tests): frequencies (the uplink
// dial from the receiver's downlink), the signal's extent per mode, band
// checks, the arm summary rows, status text.
import { formatMHz } from '../freq.js';

export const NBTX_MODES = [
  ['usb', 'USB'], ['lsb', 'LSB'], ['cw', 'CW'], ['ft8', 'FT8'], ['ft4', 'FT4'], ['tone', 'Tone'], ['two_tone', '2-tone'],
];
export const DEFAULT_XPDR = 8089.5e6;
export const modeName = (m) => NBTX_MODES.find(([v]) => v === m)?.[1] ?? m ?? '—';

/**
 * RADE V1 digital voice (FreeDV, docs/rade.md) is a mode of this front
 * end: the daemon sends USB, the browser's RADE encoder (src/nb/rade-tx.js)
 * makes the audio instead of the microphone. Its contract: USB, a linear
 * path (no compression, mic gain 0 dB), a jitter buffer of at least 150 ms
 * for its 120 ms bursts. The modes the panel offers, RADE included:
 */
export const PANEL_MODES = [['usb', 'USB'], ['lsb', 'LSB'], ['rade', 'RADE'], ['cw', 'CW'], ['ft8', 'FT8'], ['ft4', 'FT4'], ['tone', 'Tone'], ['two_tone', '2-tone']];
export const RADE_BUFFER_MS = 200;
/** The daemon configuration for a panel mode. */
export function modePatch(panelMode, cfg = {}) {
  if (panelMode === 'rade') return { mode: 'usb', compress_db: 0, mic_gain_db: 0, mic_buffer_ms: Math.max(RADE_BUFFER_MS, 150), ssb_low_hz: 300, ssb_high_hz: 2700 };
  const p = { mode: panelMode };
  // leaving RADE: the usual speech buffer again
  if (cfg.mic_buffer_ms === RADE_BUFFER_MS && ['usb', 'lsb'].includes(panelMode)) p.mic_buffer_ms = 80;
  return p;
}
/** The panel mode shown for a daemon mode and the RADE choice. */
export const panelMode = (mode, rade) => (mode === 'usb' && rade ? 'rade' : mode);

/** The uplink dial for a receiver dial (IF Hz): downlink - transponder offset. */
export const uplinkForIf = (ifHz, lnbLo, xpdr = DEFAULT_XPDR) => ifHz + lnbLo - xpdr;
/** The downlink of an uplink frequency. */
export const downlinkOfUplink = (hz, xpdr = DEFAULT_XPDR) => hz + xpdr;

/** The signal around the dial, Hz (the daemon's NbTxConfig::extent). */
export function extent(c) {
  switch (c.mode) {
    case 'usb': return [c.ssb_low_hz ?? 300, c.ssb_high_hz ?? 2700];
    case 'lsb': return [-(c.ssb_high_hz ?? 2700), -(c.ssb_low_hz ?? 300)];
    case 'cw': return [-150, 150];
    case 'ft8': return [c.ft8_audio_hz, c.ft8_audio_hz + 50];
    case 'ft4': return [c.ft8_audio_hz, c.ft8_audio_hz + 83.3];
    case 'tone': return [c.tone_hz - 10, c.tone_hz + 10];
    case 'two_tone': return [Math.min(...c.two_tone_hz) - 10, Math.max(...c.two_tone_hz) + 10];
    default: return [0, 0];
  }
}

/** Whether the whole signal lies in the band. */
export function inBand(c, limits) {
  if (!c || !limits) return true;
  const [a, b] = extent(c);
  return c.freq_hz + a >= limits.band_min_hz - 0.5 && c.freq_hz + b <= limits.band_max_hz + 0.5;
}

/** The confirmation dialog's rows: [label, value, tone]. */
export function armSummaryRows(s, { rade = false } = {}) {
  const out = s.rf_low_hz < s.band_min_hz - 0.5 || s.rf_high_hz > s.band_max_hz + 0.5;
  return [
    ['Mode', rade && s.mode === 'usb' ? 'RADE V1 digital voice (USB)' : modeName(s.mode)],
    ['Dial (uplink)', `${formatMHz(s.freq_hz, 6)} MHz`],
    ['Signal', `${formatMHz(s.rf_low_hz, 6)} – ${formatMHz(s.rf_high_hz, 6)} MHz`, out ? 'tx' : ''],
    ['Downlink', `${formatMHz(s.downlink_hz, 6)} MHz`],
    ['Allowed band', `${formatMHz(s.band_min_hz, 3)} – ${formatMHz(s.band_max_hz, 3)} MHz`],
    ['TX LO', `${formatMHz(s.tx_lo_hz, 3)} MHz (offset ${(s.offset_hz / 1e3).toFixed(0)} kHz)`],
    ['Attenuation', `${s.atten_db} dB${s.pa_gating ? ' (only while keyed)' : ''}`],
    ['Level', `${s.level_db} dBFS peak`],
    ['Limits', `${s.timeout_s} s per transmission, heartbeat ${s.heartbeat_s} s`],
  ];
}

/** dBFS for a 0..1 peak. */
export const dbfs = (p) => (p > 0 ? 20 * Math.log10(p) : -Infinity);

/** A meter fraction 0..1 for -60..0 dBFS. */
export const meterFrac = (db) => (Number.isFinite(db) ? Math.max(0, Math.min(1, (db + 60) / 60)) : 0);

const REASONS = {
  heartbeat: 'the browser stopped sending heartbeats (network, or the tab was throttled)',
  disconnected: 'the uplink connection closed',
  timeout: 'the time limit of one transmission was reached',
  arm_timeout: 'armed too long without going on air',
  'taken over': 'another browser took over the transmitter',
  error: 'a transmitter error',
  'off (REST)': 'an admin switched it off',
  'page hidden': 'this page was hidden or closed',
};
export const reasonText = (r) => REASONS[r] ?? r;
export const isAlarmReason = (r) => ['heartbeat', 'disconnected', 'timeout', 'arm_timeout', 'taken over', 'error', 'off (REST)', 'page hidden'].includes(r);
