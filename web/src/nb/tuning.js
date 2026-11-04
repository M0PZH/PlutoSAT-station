// Narrowband receiver arithmetic (docs/api.md section 6). Pure functions, no
// DOM: the dial, the passband, click-to-tune, mode changes and the S-meter.
//
// The dial (`freq_hz` of the session) is AD9363 RF / IF Hz, like the daemon:
//   USB / LSB: the (suppressed) carrier; a signal at f sounds at |f - dial|.
//   CW: the carrier that sounds at the CW pitch (the daemon shifts it there),
//       so a carrier at f is heard at the pitch when dial = f.
// Downlink (what the band plan shows) = IF + LNB LO.

export const MODES = ['usb', 'lsb', 'cw'];
export const DEFAULT_FILTERS = { usb: [2400, 2700, 3000], lsb: [2400, 2700, 3000], cw: [200, 500] };
export const DEFAULT_FILTER = { usb: 2700, lsb: 2700, cw: 500 };
export const AGC_PRESETS = ['fast', 'medium', 'slow', 'off'];

/** Click-to-tune pitch for SSB: the clicked signal is heard at this audio frequency. */
export const DEFAULT_SSB_PITCH = 1000;
export const DEFAULT_CW_PITCH = 700;

/**
 * Audio passband of an SSB filter, Hz (the daemon's `ssb_edges`, api.md 6.1:
 * 2400 -> 300..2700, 2700 -> 200..2900, 3000 -> 150..3150).
 */
export function ssbEdges(filterHz) {
  const lo = filterHz <= 2400 ? 300 : filterHz <= 2700 ? 200 : 150;
  return [lo, lo + filterHz];
}

/** Audio passband [lo, hi] Hz of a mode / filter (CW: around the pitch). */
export function audioPassband(mode, filterHz, cwPitch = DEFAULT_CW_PITCH) {
  if (mode === 'cw') return [cwPitch - filterHz / 2, cwPitch + filterHz / 2];
  return ssbEdges(filterHz);
}

/**
 * RF passband relative to the dial, [lo, hi] Hz (what the waterfall shades):
 * USB above the dial, LSB below it, CW centred on it.
 */
export function rfPassband(mode, filterHz, cwPitch = DEFAULT_CW_PITCH) {
  if (mode === 'cw') return [-filterHz / 2, filterHz / 2];
  const [lo, hi] = ssbEdges(filterHz);
  return mode === 'lsb' ? [-hi, -lo] : [lo, hi];
}

/** The audio frequency a signal at `signalHz` is heard at (negative: outside the sideband). */
export function audioPitchOf(signalHz, dialHz, mode, cwPitch = DEFAULT_CW_PITCH) {
  if (mode === 'usb') return signalHz - dialHz;
  if (mode === 'lsb') return dialHz - signalHz;
  return cwPitch + (signalHz - dialHz);        // CW: the BFO sits pitch below the carrier
}

/**
 * Click-to-tune: the dial that makes a signal at `clickHz` sound at the
 * mode's pitch. USB: dial = click - pitch; LSB: dial = click + pitch; CW:
 * dial = click (the carrier itself sounds at the CW pitch). Rounded to `step`.
 */
export function dialForClick(clickHz, mode, { ssbPitch = DEFAULT_SSB_PITCH, step = 10 } = {}) {
  const d = mode === 'usb' ? clickHz - ssbPitch : mode === 'lsb' ? clickHz + ssbPitch : clickHz;
  return step ? Math.round(d / step) * step : d;
}

/**
 * The dial after a mode change that keeps the signal that was heard at the
 * pitch where it was: USB -> CW moves the dial up by the CW pitch (the
 * carrier heard at 700 Hz in USB is dial + 700), CW -> LSB moves it up by
 * the pitch again (LSB hears dial - f), and so on. SSB <-> SSB keeps the dial.
 */
export function dialForModeChange(dialHz, from, to, cwPitch = DEFAULT_CW_PITCH) {
  if (from === to) return dialHz;
  // the frequency of a carrier heard at the CW pitch in the old mode
  const carrier = from === 'usb' ? dialHz + cwPitch : from === 'lsb' ? dialHz - cwPitch : dialHz;
  if (to === 'cw') return carrier;
  if (from !== 'cw') return dialHz;            // USB <-> LSB: the dial stays (a voice signal flips sideband anyway)
  return to === 'usb' ? carrier - cwPitch : carrier + cwPitch;
}

/** Clamp a dial to the VFO range of the overview (nb.config vfo_min_hz / vfo_max_hz). */
export function clampDial(hz, cfg) {
  const lo = cfg?.vfo_min_hz ?? -Infinity, hi = cfg?.vfo_max_hz ?? Infinity;
  return Math.min(hi, Math.max(lo, hz));
}

/** Fine-tuning step for the wheel / arrow keys over the zoom: 10 Hz (CW) or 50 Hz (SSB); with shift x10. */
export function fineStep(mode, coarse = false) {
  const s = mode === 'cw' ? 10 : 50;
  return coarse ? s * 10 : s;
}

// ---------------------------------------------------------------- S-meter

/**
 * S-meter calibration default, dB: dBm = dBFS + offset. The daemon's meter is
 * dBFS (0 dBFS = a full-scale ADC tone) in the receive passband; the antenna
 * level in dBm depends on the LNB, the cabling and the AD9363 gain, which
 * the station does not know. -24 dB puts the band noise of the simulated
 * transponder (-93.5 dBFS in a 2.7 kHz USB filter) at -117.5 dBm: S1-S2, as
 * QO-100 band noise is usually reported. Adjust it per station (Settings) so
 * that the empty band reads S1-S2 in USB 2.7 kHz.
 */
export const DEFAULT_S_CAL_DB = -24;

/** dBm of S9 (HF convention, IARU Region 1 R.1: S9 = -73 dBm, 6 dB per S unit), as HamUI's Meter 's'. */
export const S9_DBM = -73;

/**
 * Passband level (dBFS) to the S scale.
 * @returns {{dbm:number, s:number, over:number, label:string}} s 0..9, over: dB above S9 (multiples of 10 in the label)
 */
export function sMeter(dbfs, calDb = DEFAULT_S_CAL_DB) {
  if (!Number.isFinite(dbfs)) return { dbm: -Infinity, s: 0, over: 0, label: 'S0' };
  const dbm = dbfs + calDb;
  if (dbm <= S9_DBM) {
    const s = Math.max(0, Math.round((dbm - (S9_DBM - 54)) / 6));
    return { dbm, s, over: 0, label: `S${s}` };
  }
  const over = Math.round((dbm - S9_DBM) / 10) * 10;
  return { dbm, s: 9, over, label: over > 0 ? `S9+${over}` : 'S9' };
}

// ---------------------------------------------------------------- formatting

/** 10489750000 -> "10489.750.000" style grouping is the FrequencyDisplay's; this is the short text form. */
export function formatKHz(hz, decimals = 3) {
  return hz == null || !Number.isFinite(hz) ? '—' : (hz / 1e6).toFixed(decimals + 3);
}

export const modeLabel = (m) => (m ? m.toUpperCase() : '—');
