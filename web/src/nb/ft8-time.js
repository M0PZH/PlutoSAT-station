// FT8 / FT4 slot timing for the foreground decoder, pure (no DOM, no
// worker: for the node tests). See ft8.js.
//
// The decoder needs each sample's UTC: FT8 slots start at UTC seconds
// divisible by 15 (FT4: 7.5), and a transmission starts 0.5 s into its slot
// (the decoder searches -2.0 .. +2.5 s around that). The board's wall clock
// cannot be trusted (it has no RTC or NTP and may say 2024), so UTC comes
// from the BROWSER's clock (Date.now(), assumed NTP-synchronised, as WSJT-X
// assumes of the PC clock) and the time stamps of the daemon's monotonic
// clock:
//
//   kind 5 `recvUs`    the daemon's CLOCK_MONOTONIC when it read the nbiq ring
//                      data that completed the block (api.md 6.3)
//   ServerClock        daemon µs -> performance.now() (from /api/info clock.mono_us
//                      and pong.mono_us, half the round trip assumed each way)
//   Date.now() - performance.now()   performance time -> UTC (browser clock)
//
// so the block's last sample left the demodulator at recvUtc, and sample k
// of the session (the sample counter, 12000 per second) was on the air at
//   utc(k) = recvUtc - (counter + N - k) / rate - delay
// with `delay` the demodulator's delay (session audio_delay_ms; the RF
// front end and the ring read period add a few more ms, ignored). Without
// recvUs (or before the clock is known) the block's arrival in the browser
// is used instead (adds the network delay, ~ms on a LAN). Stamps can only
// be late (queueing, jitter), never early, so the estimate of utc(0) is the
// minimum over the last 10 s of blocks; it follows the drift between the
// board's sample clock and the browser's clock.

export const SLOT_SECONDS = Object.freeze({ FT8: 15, FT4: 7.5 });

/** UTC start (s) of the slot containing `t` (UTC s). */
export function slotStart(t, period = 15) {
  return Math.floor(t / period + 1e-9) * period;
}

/** "HHMMSS" of a UTC time in seconds (as DecodeList shows it). */
export function utcLabel(t) {
  return new Date(Math.round(t * 1000)).toISOString().slice(11, 19).replace(/:/g, '');
}

/** UTC of the session's sample counter, from the block time stamps (see above). */
export class Ft8Clock {
  /** @param {{rate?: number, window?: number}} o  window: seconds of blocks the minimum is taken over */
  constructor({ rate = 12000, window = 10 } = {}) {
    this.rate = rate;
    this.window = window;
    this.reset();
  }

  reset() {
    this.q = [];             // monotonic deque of {t, v}: v = UTC of counter 0 seen by one block
    this.source = null;      // 'daemon' | 'arrival'
  }

  /**
   * One block: `counter` (its first sample), `samples`, `utc` (UTC s when
   * its last sample was read: daemon stamp or arrival), `delay` (s).
   * Returns the estimate of the UTC of counter 0.
   */
  add({ counter, samples, utc, delay = 0, source = 'daemon' }) {
    if (this.source && source !== this.source) this.q.length = 0;   // daemon stamps and arrivals do not mix
    this.source = source;
    const v = utc - (counter + samples) / this.rate - delay;
    const q = this.q;
    while (q.length && q[q.length - 1].v >= v) q.pop();
    q.push({ t: utc, v });
    while (q.length > 1 && q[0].t < utc - this.window) q.shift();
    return q[0].v;
  }

  /** The current estimate (UTC s of counter 0), or null. */
  get origin() { return this.q.length ? this.q[0].v : null; }

  /** UTC (s) of sample `counter`, or null. */
  utcOf(counter) { const o = this.origin; return o == null ? null : o + counter / this.rate; }
}

/**
 * Turns the session's blocks into the contiguous, UTC-stamped stream that
 * plutosat-ft8's worker expects (`{type: 'audio', samples, sampleRate,
 * time}`, "blocks must be contiguous"): the worker counts samples to cut the
 * slots, so the stream position `pos` (UTC of the next sample) only ever
 * advances by the samples sent. Where a block's UTC (from the clock) is
 * ahead of `pos` (lost blocks, a counter gap, the estimate moving) the
 * difference is sent as silence; where it is behind, that many samples are
 * dropped. Up to `tolerance` of difference is left alone. A jump of more
 * than one slot forward restarts the stream there (the worker finishes the
 * old slot); a step back of more than `maxBack` (the browser clock was set)
 * flushes the worker's slot first.
 *
 * Times go to the worker relative to `base` (midnight UTC of the first
 * block; slots stay aligned). The worker cuts slots in integer sample
 * numbers (ft8-slots.js) and takes absolute Unix times as well; the
 * relative times were the work-around for an older worker that compared
 * float slot indices (at 1.7e9 s a boundary could come out one ulp
 * early). Add `base` to the slot times the worker reports.
 */
export class Ft8Feed {
  constructor({ rate = 12000, period = 15, tolerance = 0.005, maxBack = 2 } = {}) {
    this.rate = rate;
    this.period = period;
    this.tolerance = tolerance;
    this.maxBack = maxBack;
    this.pos = null;          // relative to base
    this.base = null;
    this.stats = { blocks: 0, silence: 0, dropped: 0, restarts: 0 };
  }

  reset() { this.pos = null; }

  /**
   * @param {Float32Array} samples  the block
   * @param {number} utc  UTC (s) of its first sample
   * @returns {Array<object>} messages for the worker, in order (`time` relative to `base`)
   */
  push(samples, utcAbs) {
    this.stats.blocks++;
    if (this.base == null) this.base = Math.floor(utcAbs / 86400) * 86400;
    const utc = utcAbs - this.base;
    const out = [];
    const send = (s) => {
      if (!s.length) return;
      out.push({ type: 'audio', samples: s, sampleRate: this.rate, time: this.pos });
      this.pos += s.length / this.rate;
    };
    if (this.pos == null) { this.pos = utc; send(samples); return out; }
    const err = utc - this.pos;
    if (err > this.period || err < -this.maxBack) {
      // a long outage, or the clock stepped back: start over at the block's time
      this.stats.restarts++;
      if (err < 0) out.push({ type: 'flush' });
      this.pos = utc;
      send(samples);
      return out;
    }
    if (err > this.tolerance) {
      const n = Math.round(err * this.rate);
      this.stats.silence += n;
      send(new Float32Array(n));
      send(samples);
    } else if (err < -this.tolerance) {
      const n = Math.min(samples.length, Math.round(-err * this.rate));
      this.stats.dropped += n;
      send(samples.subarray(n));
    } else send(samples);
    return out;
  }
}

/** int16 PCM -> float (-1..1) for the decoder (the scale does not matter to it). */
export function pcmToFloat(pcm) {
  const out = new Float32Array(pcm.length);
  for (let i = 0; i < pcm.length; i++) out[i] = pcm[i] / 32768;
  return out;
}

/**
 * A decode result of the worker (plutosat-ft8 JSON) as a DecodeList row,
 * with the RF (IF) frequency of its tone 0: the receiver's dial and mode at
 * the time of the slot place the audio frequency on the band.
 */
export function decodeRow(r, { dialHz = null, mode = 'usb', cwPitch = 700 } = {}) {
  const rfHz = dialHz == null ? null
    : mode === 'lsb' ? dialHz - r.freq
      : mode === 'cw' ? dialHz + r.freq - cwPitch
        : dialHz + r.freq;
  return {
    // dt to 0.1 s as WSJT-X shows it, without a "-0.0"
    time: r.slot * 1000, snr: r.snr, dt: Math.round(r.dt * 10) / 10 || 0, freq: r.freq, message: r.text,
    info: r.suspect ? '?' : '', slot: r.slot, mode: r.mode, rfHz, de: r.de ?? null,
  };
}

/** Rows already shown (a slot decoded twice after a flush): keyed by slot and text. */
export class DecodeDedupe {
  constructor(keep = 8) { this.keep = keep; this.slots = new Map(); }
  fresh(row) {
    let set = this.slots.get(row.slot);
    if (!set) {
      set = new Set();
      this.slots.set(row.slot, set);
      while (this.slots.size > this.keep) this.slots.delete(this.slots.keys().next().value);
    }
    if (set.has(row.message)) return false;
    set.add(row.message);
    return true;
  }
}
