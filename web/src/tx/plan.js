// DATV transmit helpers (docs/api.md section 7): frequency checks, the
// encoder settings from the daemon's plan, codec strings, the rate control
// loop, the audio capture time stamps, the arm summary. Pure: no DOM, node
// tests.
import { formatMHz, formatOffset, formatSymRate, codeLabel, formatBitrate } from '../freq.js';

/** QO-100 wideband: downlink = uplink + 8089.5 MHz (the transponder's conversion). */
export const QO100_CONVERSION_HZ = 8089.5e6;
export const DAC_RATE_HZ = 12e6;
/** |offset| + half the signal within this fraction of the DAC rate (api.md 7.2). */
export const OFFSET_LIMIT = 0.45;
export const TX_SYM_RATES = [33000, 66000, 125000, 250000, 333000, 500000, 1000000, 1500000, 2000000];
/** The QPSK MODCODs every TX core sends (the list before protocol 1.14). */
export const TX_MODCODS = ['qpsk1/4', 'qpsk1/3', 'qpsk2/5', 'qpsk1/2', 'qpsk3/5', 'qpsk2/3', 'qpsk3/4', 'qpsk4/5', 'qpsk5/6', 'qpsk8/9', 'qpsk9/10'];

/**
 * What the transmitter core sends (`/api/info` `tx_core`, 1.14: 8PSK and
 * short frames from TX core 1.2): `{ modcods, short }`; an older daemon:
 * the QPSK list, normal frames.
 */
export function txCodes(info) {
  const t = info?.tx_core;
  return { modcods: t?.modcods?.length ? t.modcods : TX_MODCODS, short: !!t?.short_frames };
}
export const ROLLOFFS = [0.35, 0.25, 0.2];
export const ATTEN_MAX_DB = 89.75;

/** The picture sizes offered (16:9), largest first. */
export const RESOLUTIONS = [[1280, 720], [960, 540], [854, 480], [640, 360], [426, 240], [320, 180]];
export const FPS_CHOICES = [30, 25, 20, 15, 12.5, 10, 8, 5];

export const occupiedHz = (symRate, rolloff) => symRate * (1 + rolloff);
export const downlinkOfUplink = (hz) => hz + QO100_CONVERSION_HZ;

/**
 * Whether a transmit configuration is acceptable (the daemon's rules, api.md 7.2).
 * @param {{freq_hz:number, offset_hz:number, sym_rate:number, rolloff:number, atten_db?:number}} c
 * @param {{band_min_hz:number, band_max_hz:number, atten_max_db?:number}} limits
 * @returns {{ok:boolean, errors:string[], txLo:number, low:number, high:number, occupied:number}}
 */
export function checkTxConfig(c, limits = {}, dacRate = DAC_RATE_HZ) {
  const errors = [];
  const occ = occupiedHz(c.sym_rate, c.rolloff);
  const low = c.freq_hz - occ / 2, high = c.freq_hz + occ / 2;
  const bMin = limits.band_min_hz ?? 2401.5e6, bMax = limits.band_max_hz ?? 2409.5e6;
  if (!Number.isFinite(c.freq_hz)) errors.push('frequency: not a number');
  else if (low < bMin - 0.5 || high > bMax + 0.5) {
    errors.push(`the signal (${formatMHz(low, 4)} .. ${formatMHz(high, 4)} MHz) is outside the band ${formatMHz(bMin, 3)} .. ${formatMHz(bMax, 3)} MHz`);
  }
  if (!Number.isFinite(c.offset_hz)) errors.push('offset: not a number');
  else if (Math.abs(c.offset_hz) + occ / 2 > OFFSET_LIMIT * dacRate) {
    errors.push(`offset ${formatOffset(c.offset_hz)} + half the signal exceeds ±${(OFFSET_LIMIT * dacRate / 1e6).toFixed(1)} MHz`);
  }
  const amax = limits.atten_max_db ?? ATTEN_MAX_DB;
  if (c.atten_db != null && !(c.atten_db >= 0 && c.atten_db <= amax)) errors.push(`attenuation outside 0 .. ${amax} dB`);
  return { ok: !errors.length, errors, txLo: c.freq_hz - c.offset_hz, low, high, occupied: occ };
}

/** The resolution closest to (w, h) that is not larger, else the smallest. */
export function snapResolution(w, h) {
  return RESOLUTIONS.find(([rw, rh]) => rw <= w + 1 && rh <= h + 1) ?? RESOLUTIONS[RESOLUTIONS.length - 1];
}

/**
 * The encoder settings: the plan's recommendations (api.md 7.4
 * `recommended`) unless the user chose otherwise.
 * @param {object} plan  the daemon's plan (GET /api/tx/plan, tx.rate)
 * @param {{resolution?:string, fps?:number|'auto', keyintS?:number|'auto', rateScale?:number}} prefs
 *   resolution 'auto' | 'WxH'; rateScale: fraction of the plan's video target (0.3 .. 1)
 */
export function encoderSettings(plan, prefs = {}) {
  const rec = plan?.recommended ?? {};
  let width = rec.width ?? 640, height = rec.height ?? 360;
  if (prefs.resolution && prefs.resolution !== 'auto') {
    const m = /^(\d+)x(\d+)$/.exec(prefs.resolution);
    if (m) { width = +m[1]; height = +m[2]; }
  }
  const fps = prefs.fps && prefs.fps !== 'auto' ? +prefs.fps : (rec.fps ?? 25);
  const keyintS = prefs.keyintS && prefs.keyintS !== 'auto' ? +prefs.keyintS : (rec.keyint_s ?? 2);
  const scale = Math.max(0.1, Math.min(1, prefs.rateScale ?? 1));
  const videoBps = Math.max(8000, Math.floor((plan?.video_bps ?? 300000) * scale));
  const audioBps = plan?.audio_bps ?? rec.opus_bps ?? 32000;
  return {
    width: width & ~1, height: height & ~1, fps,
    keyintFrames: Math.max(1, Math.round(keyintS * fps)), keyintS,
    videoBps, audioBps,
    opusFrameMs: rec.opus_frame_ms ?? 20,
  };
}

/** Macroblocks per second -> the smallest H.264 level that carries it (Table A-1), as the hex byte. */
export function h264Level(w, h, fps) {
  const mbs = Math.ceil(w / 16) * Math.ceil(h / 16), rate = mbs * fps;
  const levels = [[0x1e, 1620, 40500], [0x1f, 3600, 108000], [0x20, 5120, 216000], [0x28, 8192, 245760], [0x2a, 8704, 522240], [0x32, 22080, 589824]];
  for (const [lv, maxFs, maxRate] of levels) if (mbs <= maxFs && rate <= maxRate) return lv;
  return 0x33;
}

/**
 * WebCodecs codec strings to try for a video codec, best first.
 * @param {'h264'|'h265'|'av1'} codec
 */
export function videoCodecStrings(codec, w = 1280, h = 720, fps = 25) {
  if (codec === 'h264') {
    const lv = h264Level(w, h, fps).toString(16).toUpperCase().padStart(2, '0');
    // High, Main, Constrained Baseline (realtime encoders make no B-frames in any of them)
    return [`avc1.6400${lv}`, `avc1.4D00${lv}`, `avc1.42E0${lv}`];
  }
  if (codec === 'h265') return ['hev1.1.6.L120.B0', 'hvc1.1.6.L120.B0', 'hev1.1.6.L93.B0', 'hvc1.1.6.L93.B0'];
  if (codec === 'av1') return ['av01.0.08M.08', 'av01.0.05M.08', 'av01.0.04M.08'];
  return [];
}

export const VIDEO_CODECS = [['h265', 'H.265 / HEVC'], ['h264', 'H.264 / AVC'], ['av1', 'AV1']];
export const AUDIO_CODECS = [['opus', 'Opus'], ['aac', 'AAC-LC'], ['none', 'No sound']];
export const AUDIO_CODEC_STRING = { opus: 'opus', aac: 'mp4a.40.2' };

/** The VideoEncoder configuration (format annexb: no description, parameter sets in band). */
export function videoEncoderConfig(codec, codecString, s, { bitrateMode = 'constant', hardwareAcceleration = 'no-preference' } = {}) {
  const cfg = {
    codec: codecString, width: s.width, height: s.height, bitrate: s.videoBps, framerate: s.fps,
    latencyMode: 'realtime', bitrateMode, hardwareAcceleration,
  };
  if (codec === 'h264') cfg.avc = { format: 'annexb' };
  if (codec === 'h265') cfg.hevc = { format: 'annexb' };
  return cfg;
}

export function audioEncoderConfig(codec, s, channels = 1) {
  const cfg = { codec: AUDIO_CODEC_STRING[codec], sampleRate: 48000, numberOfChannels: channels, bitrate: s.audioBps, bitrateMode: 'constant' };
  if (codec === 'opus') cfg.opus = { frameDuration: Math.round(s.opusFrameMs * 1000), application: 'audio' };
  if (codec === 'aac') cfg.aac = { format: 'adts' };
  return cfg;
}

/**
 * The video bit rate control: the daemon's target (tx.rate video_bps x
 * the user's scale) corrected by what the encoder actually produces and
 * by the daemon's mux queue. The encoder is reconfigured only when the
 * rate moves by more than `step` and not more often than `minIntervalS`.
 *
 *   rc.setTarget(bps); rc.noteOutput(bytes, t); const r = rc.update(status, t); if (r) encoder.setBitrate(r);
 */
export class RateController {
  constructor({ step = 0.04, minIntervalS = 2, window = 3, floor = 0.6 } = {}) {
    Object.assign(this, { step, minIntervalS, window, floor });
    this.target = 0;          // what the daemon wants (after the user's scale)
    this.factor = 1;          // correction, floor .. 1.1
    this.current = 0;         // what the encoder is configured with
    this.lastChange = -Infinity;
    this.out = [];            // [{t, bytes}] encoder output
    this.lastDropped = null;
    this.reason = '';
    // frame thinning: encode every `skip`-th frame when the encoder cannot get down to the rate
    // (browser encoders have a floor: 300-500 B per P frame at 320x180)
    this.skip = 1;
    this.overSince = null;
    this.underSince = null;
  }

  setTarget(bps) { if (bps > 0 && Math.abs(bps - this.target) > 1) { this.target = bps; this.factor = Math.min(this.factor, 1); } }

  noteOutput(bytes, t) {
    this.out.push({ t, bytes });
    while (this.out.length && this.out[0].t < t - this.window) this.out.shift();
  }

  /** The encoder's output rate over the window, bit/s (null until a window is full). */
  outputBps(t) {
    if (this.out.length < 2 || t - this.out[0].t < this.window * 0.8) return null;
    const bytes = this.out.reduce((a, o) => a + o.bytes, 0);
    return (bytes * 8) / (t - this.out[0].t);
  }

  /**
   * One step; `status` is the newest tx.status (or null). Returns the new
   * encoder bit rate when it should change, else null.
   */
  update(status, t) {
    if (!(this.target > 0)) return null;
    let f = this.factor;
    const mux = status?.mux, up = status?.uplink;
    // drops only: the P frames skipped after a drop up to the next key frame
    // (tens of them) are its consequence, not more overshoot
    const dropped = up ? (up.video_dropped ?? 0) : null;
    const newDrops = this.lastDropped != null && dropped != null && dropped > this.lastDropped;
    if (dropped != null) this.lastDropped = dropped;
    // the muxer takes a PLFRAME's worth at a time, so the queue swings by a frame (1 s at 33 kS/s): only what is above counts
    const swing = status?.frames?.frame_ms ?? 0;
    const qFill = mux?.queue_max_ms ? Math.max(0, mux.queue_ms - swing) / mux.queue_max_ms : 0;
    const out = this.outputBps(t);
    if (newDrops) { f *= 0.85; this.reason = 'video dropped at the station'; }
    else if (qFill > 0.5) { f *= 0.95; this.reason = 'station queue over half full'; }
    else if (out != null && out > this.target * 1.08) { f *= Math.max(0.8, this.target / out); this.reason = 'encoder above target'; }
    else if (qFill < 0.25 && (out == null || out < this.target * 1.02)) { f = Math.min(1, f * 1.02); if (f === 1) this.reason = ''; }
    this.factor = Math.max(this.floor, Math.min(1, f));
    this._thin(out, t);
    const want = Math.round(this.target * this.factor);
    if (!this.current) { this.current = want; this.lastChange = t; return want; }
    if (t - this.lastChange < this.minIntervalS && !newDrops) return null;
    // small steps are not worth a reconfiguration, except the last one back to the full target
    if (Math.abs(want - this.current) / this.current < this.step && !(this.factor === 1 && want !== this.current)) return null;
    this.current = want;
    this.lastChange = t;
    return want;
  }

  /** Halve the frame rate after 3 s above 1.25 x the target at the lowest bit rate; back after 6 s below half. */
  _thin(out, t) {
    if (out == null) return;
    const atFloor = this.factor <= this.floor + 1e-9;
    if (atFloor && out > this.target * 1.25) { this.overSince ??= t; } else this.overSince = null;
    if (this.skip > 1 && out < this.target * 0.5) { this.underSince ??= t; } else this.underSince = null;
    if (this.overSince != null && t - this.overSince >= 3 && this.skip < 4) {
      this.skip *= 2; this.overSince = null; this.out = [];
      this.reason = `the encoder cannot reach the rate: every ${this.skip}${this.skip === 2 ? 'nd' : 'th'} frame`;
    } else if (this.underSince != null && t - this.underSince >= 6) {
      this.skip /= 2; this.underSince = null; this.out = [];
    }
  }

  reset() { this.current = 0; this.factor = 1; this.out = []; this.lastDropped = null; this.lastChange = -Infinity; this.reason = ''; this.skip = 1; this.overSince = null; this.underSince = null; }
}

/**
 * Capture time stamps for audio blocks that arrive from an AudioWorklet:
 * the sample count gives a smooth timeline; its offset to the page clock
 * is the smallest (arrival - block end) seen (arrivals can only be late),
 * corrected by at most `slewUs` per block, rebased when it is off by more
 * than `resetUs` (the audio device restarted, the tab was asleep).
 */
export class StampClock {
  constructor({ sampleRate = 48000, slewUs = 200, resetUs = 100000 } = {}) {
    Object.assign(this, { sampleRate, slewUs, resetUs });
    this.base = null;         // µs of sample 0
    this.samples = 0;
    this.minLate = Infinity;
    this.rebases = 0;
  }

  /**
   * A block of `n` samples arrived at `arrivalUs`; returns its first sample's time stamp (µs).
   */
  stamp(n, arrivalUs) {
    const dur = (n / this.sampleRate) * 1e6;
    if (this.base == null) { this.base = arrivalUs - dur; this.samples = 0; }
    let ts = this.base + (this.samples / this.sampleRate) * 1e6;
    const late = arrivalUs - (ts + dur);       // >= 0 when the timeline is right (the block came after its end)
    if (late < -this.resetUs || late > this.resetUs) {
      this.base = arrivalUs - dur - (this.samples / this.sampleRate) * 1e6;
      this.rebases++;
      ts = this.base + (this.samples / this.sampleRate) * 1e6;
    } else if (late < 0) {
      // ahead of the page clock: move back at once
      this.base += late;
      ts += late;
    } else {
      // late: the delivery delay, or the device clock slower than the page clock; follow the minimum slowly
      this.minLate = Math.min(this.minLate * 0.99 + late * 0.01, late);
      const corr = Math.min(this.slewUs, this.minLate);
      if (corr > 0 && this.minLate > 5000) { this.base += corr; ts += corr; this.minLate -= corr; }
    }
    this.samples += n;
    return Math.round(ts);
  }

  reset() { this.base = null; this.samples = 0; this.minLate = Infinity; }
}

/** Human text for a tx.state reason (api.md 7.1). */
export function reasonText(reason) {
  switch (reason) {
    case 'heartbeat': return 'Watchdog: no heartbeat from the controlling browser (network stall, or the page was frozen)';
    case 'disconnected': return 'Watchdog: the controlling uplink connection closed';
    case 'timeout': return 'Watchdog: the transmission reached its time limit (timeout_s); arm again to go on';
    case 'arm_timeout': return 'Watchdog: armed too long without going on air';
    case 'taken over': return 'Another admin took over the transmitter';
    case 'off (REST)': return 'Switched off by an admin (emergency off)';
    case 'config': return 'The transmitter restarted for a new configuration';
    case 'error': return 'Stopped by an error';
    case 'shutdown': return 'The station daemon shut down';
    case 'page hidden': return 'Switched off because this page was hidden or closed';
    default: return reason || '';
  }
}

/** Whether a stop reason should be shown as a warning (the watchdogs, errors, other admins). */
export const isAlarmReason = (r) => ['heartbeat', 'disconnected', 'timeout', 'arm_timeout', 'taken over', 'off (REST)', 'error', 'shutdown', 'page hidden'].includes(r);

/**
 * The confirmation dialog's rows: [label, value, tone?]. The band is the
 * summary's (tx.armed, protocol 1.4), else the slot's limits.
 */
export function armSummaryRows(summary, limits = {}) {
  const s = summary || {};
  const occ = s.occupied_hz ?? occupiedHz(s.sym_rate ?? 0, s.rolloff ?? 0.35);
  const lo = (s.freq_hz ?? 0) - occ / 2, hi = (s.freq_hz ?? 0) + occ / 2;
  const fromSummary = s.band_min_hz != null && s.band_max_hz != null;
  const bMin = fromSummary ? s.band_min_hz : limits?.band_min_hz, bMax = fromSummary ? s.band_max_hz : limits?.band_max_hz;
  const inBand = bMin == null || (lo >= bMin - 0.5 && hi <= bMax + 0.5);
  return [
    ['Uplink carrier', `${formatMHz(s.freq_hz, 4)} MHz`],
    ['Downlink (QO-100)', `${formatMHz(downlinkOfUplink(s.freq_hz ?? 0), 4)} MHz`],
    ['Occupied', `${formatMHz(lo, 4)} .. ${formatMHz(hi, 4)} MHz (${(occ / 1e3).toFixed(0)} kHz)`],
    ['Band', bMin != null ? `${formatMHz(bMin, 3)} .. ${formatMHz(bMax, 3)} MHz${inBand ? '' : ' — OUTSIDE'}` : '—', inBand ? '' : 'tx'],
    ['TX LO', `${formatMHz(s.tx_lo_hz, 4)} MHz (NCO offset ${formatOffset(s.offset_hz)})`],
    ['Symbol rate', formatSymRate(s.sym_rate)],
    ['MODCOD', `${codeLabel(s.modcod, s.short) ?? '—'}${s.pilots ? ', pilots' : ''}, roll-off ${s.rolloff ?? '—'}`],
    ['Attenuation', `${s.atten_db ?? '—'} dB${s.atten_db != null && s.atten_db < 10 ? ' (near full power)' : ''}`, s.atten_db != null && s.atten_db < 10 ? 'warn' : ''],
    ...(s.power ? [['Output', powerText(s.power)]] : []),
    ['Callsign', s.callsign ?? '—'],
    ['Signal', s.carrier_only ? 'Unmodulated carrier (test tone)' : 'DVB-S2 with this browser\'s video and sound'],
    ['Limits', `on air at most ${s.timeout_s ?? '—'} s; off ${s.heartbeat_s ?? '—'} s after the last heartbeat`],
  ];
}

/**
 * The output at an attenuation from a power object (api.md 7.8: the core's
 * digital level, the calibration if there is one): rel = dB relative to a
 * 0 dBFS signal at 0 dB attenuation; dbm only when calibrated.
 */
export function powerAt(p, attenDb) {
  if (!p || p.level_dbfs == null || !Number.isFinite(attenDb)) return { rel: null, dbm: null };
  const rel = p.level_dbfs - attenDb;
  return { rel, dbm: p.cal_dbm_0dbfs != null ? p.cal_dbm_0dbfs + rel : null };
}

/** "≈ -21.0 dBm (note)" when calibrated, else "-33.0 dB re full scale (not calibrated)". */
export function powerText(p, attenDb = p?.atten_db) {
  const { rel, dbm } = powerAt(p, attenDb);
  if (rel == null) return '—';
  if (dbm != null) return `≈ ${dbm.toFixed(1)} dBm${p.note ? ` (${p.note})` : ''}`;
  return `${rel.toFixed(1)} dB re full scale (signal ${p.level_dbfs.toFixed(1)} dBFS − ${attenDb} dB; not calibrated)`;
}

/** tx.status.keyframe (api.md 7.4) as a line. */
export function keyframeText(k) {
  if (!k || k.ms == null) return '—';
  const src = { default: 'start value', measured: 'measured', manual: 'manual' }[k.source] ?? k.source;
  let t = `${k.mode} · ${Math.round(k.ms)} ms (${k.frames} frames, ${src}) · delay ${Math.round(k.delay_ms ?? 0)} ms`;
  const m = k.measured;
  if (m?.ratio != null) t += ` · key frames ${m.ratio}× the others at ${m.fps} fps (${m.samples} GOPs)`;
  else if (m?.key_frames) t += ' · measuring…';
  if (k.next?.ms != null && Math.abs(k.next.ms - k.ms) >= 1) t += ` · next transmission ${Math.round(k.next.ms)} ms`;
  return t;
}

/** Planned rates as a short line: "video 338.9 kbit/s + audio 24 kbit/s of 440.8 kbit/s". */
export function planLine(p) {
  if (!p) return '—';
  return `video ${formatBitrate(p.video_bps)} + audio ${formatBitrate(p.audio_bps)} of ${formatBitrate(p.ts_capacity_bps)} TS`;
}

/**
 * Glass-to-air estimate, ms: capture -> encoded (the browser), the uplink
 * (half the round trip + what waits in the socket buffer), the daemon's
 * daemon_to_air_ms, and the access unit's own air time.
 */
export function glassToAirMs({ encodeMs, rttMs, bufferedBytes = 0, uplinkBps = 0, daemonToAirMs, auBytes = 0, capacityBps = 0 }) {
  if (encodeMs == null || daemonToAirMs == null) return null;
  const buf = uplinkBps > 0 ? (bufferedBytes * 8 / uplinkBps) * 1000 : 0;
  const air = capacityBps > 0 ? (auBytes * 8 / capacityBps) * 1000 : 0;
  return encodeMs + (rttMs ?? 0) / 2 + buf + daemonToAirMs + air;
}

/**
 * Whether rx0 sees the own transmission through the AD9363 digital
 * loopback (at the TX offset) rather than via QO-100. `choice`: 'auto'
 * (the daemon's report: tx.status / /api/radio `loopback`, protocol 1.4;
 * a daemon without it: loopback only in --sim), 'loopback', 'qo100'.
 */
export function rxPathIsLoopback(choice, { status, radio, hardware } = {}) {
  if (choice === 'loopback') return true;
  if (choice === 'qo100') return false;
  const lb = status?.loopback ?? radio?.loopback;
  if (typeof lb === 'string') return lb === 'digital';
  return hardware === 'sim';
}

/**
 * Seconds until the arm timeout switches off: the daemon's countdown
 * (an armed tx.status's `arm_expires_in_s`, 1.4) less the status's age
 * (`_rx`: when it arrived, performance.now ms), else the local estimate
 * from tx.armed (`arm.expiresAt`, performance.now ms), else null.
 */
export function armSecondsLeft(status, arm, now = performance.now()) {
  if (status?.state === 'armed' && typeof status.arm_expires_in_s === 'number') {
    const age = status._rx != null ? Math.max(0, now - status._rx) / 1000 : 0;
    return Math.max(0, status.arm_expires_in_s - age);
  }
  return arm?.expiresAt != null ? Math.max(0, (arm.expiresAt - now) / 1000) : null;
}

/**
 * rx0 settings that receive the own transmission: in --sim (and with the
 * AD9363 loopback) at the TX offset; `cable` (TX cabled to RX through an
 * attenuator, no conversion): the carrier (TX LO + offset) from the RX LO,
 * with the LOs as read back (`txLoHz`, else freq - offset: equal LOs give
 * the TX offset exactly, without the synthesizers' few-Hz rounding); else
 * the QO-100 downlink (uplink + 8089.5 MHz - LNB LO - RX LO).
 */
export function rxForTx(c, { hardware, rxLoHz = 0, lnbLo = 9750e6, loopback = hardware === 'sim', cable = false, txLoHz = null } = {}) {
  const offset = cable ? c.offset_hz + ((txLoHz ?? c.freq_hz - c.offset_hz) - rxLoHz) : loopback ? c.offset_hz : c.freq_hz + QO100_CONVERSION_HZ - lnbLo - rxLoHz;
  return { loop: loopback && !cable, cable, patch: { sym_rate: c.sym_rate, modcod: c.modcod, pilots: !!c.pilots, short: !!c.short, rolloff: c.rolloff, gold: c.gold ?? 0, offset_hz: Math.round(offset) } };
}
