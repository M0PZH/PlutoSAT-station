// Narrowband audio playout (docs/api.md 6.4): the session's 12 kHz int16
// blocks (binary kind 5) into hamui/media's AudioStreamPlayer, with the
// arrival time of each message for its jitter-adaptive buffer target.
//
// The sample counter is the time axis (12000 per second from 0 at nb.open;
// it counts lost samples too) and goes to the player as each block's stream
// time. A gap (flag bit 1, or a counter that does not continue the previous
// block) means audio is missing: AudioStreamPlayer plays the missing stretch
// as silence (fillGaps, up to NB_MAX_GAP), so the buffer keeps its fill and
// the block plays at its counter position; after a longer stall the blocks
// play on (the buffer has run dry and restarts at the target fill). A
// counter that went backwards or a new session flushes the buffer
// (timeline.js). A retune or mode change is no gap.
import { AudioStreamPlayer } from 'hamui/media';
import { NbTimeline } from './timeline.js';

export const NB_AUDIO_DEFAULT_TARGET = 0.08;    // s: the minimum buffer (api.md: 60-100 ms is enough on a LAN)
export const NB_MAX_GAP = 0.25;                 // s: the longest gap played as silence

/**
 * A player for decoded speech (RADE, rade.js): its own stream time, the
 * buffer covers the decoder's 120 ms bursts.
 */
export function createSpeechPlayer({ target = 0.2 } = {}) {
  return new AudioStreamPlayer({ target, channels: 2, startReserve: 0, fillGaps: false });
}

export class NbAudio {
  /** @param {{target?: number}} o  minimum buffer, s */
  constructor({ target = NB_AUDIO_DEFAULT_TARGET } = {}) {
    // startReserve 0: the (small) target applies from the first block; the
    // jitter estimate raises it once arrivals are known
    this.asp = new AudioStreamPlayer({ target, channels: 2, startReserve: 0, fillGaps: true, maxGap: NB_MAX_GAP });
    this.timeline = new NbTimeline();
    this.rate = 12000;
    this.blocks = 0;
    this.bytes = 0;
    this.seqGaps = 0;
    this.lastAt = null;
    this._muted = false;
    this._suppressed = false;
  }

  static get supported() { return AudioStreamPlayer.supported; }

  /** Start sound (from a click or tap). */
  start() { return this.asp.start(); }
  get running() { return this.asp.running; }
  set volume(v) { this.asp.volume = v; }
  get volume() { return this.asp.volume; }
  set muted(m) { this._muted = !!m; this.asp.muted = this._muted || this._suppressed; }
  get muted() { return this._muted; }
  /** Silence the receiver's sound without touching the user's mute (RADE plays the decoded speech instead). */
  set suppressed(s) { this._suppressed = !!s; this.asp.muted = this._muted || this._suppressed; }
  get suppressed() { return this._suppressed; }
  setTarget(sec) { this.asp.setTarget(sec); }
  level() { return this.running ? this.asp.level() : 0; }

  /**
   * A parsed kind-5 message. `f.at` is its arrival (performance.now() s,
   * set by the socket when the message came in); `f.gap` the messages the
   * socket's sequence check found missing.
   */
  push(f) {
    this.blocks++;
    this.bytes += f.pcm.byteLength;
    this.seqGaps += f.gap || 0;
    this.lastAt = f.at ?? performance.now() / 1000;
    const rate = f.sampleRate || 12000;
    if (rate !== this.rate) { this.rate = rate; this.timeline.reset(); }
    const r = this.timeline.block({ counter: f.counter, samples: f.samples, gap: f.nbGap, session: f.session });
    if (r.action === 'restart') this.asp.flush();
    this.asp.push(f.pcm, { rate, channels: 1, time: f.counter / rate, arrival: this.lastAt });
  }

  /** The session ended or changed: the next block starts over. */
  reset() { this.timeline.reset(); this.asp.flush(); }

  stats() {
    const s = this.asp.stats();
    // gaps / gapSeconds: the stretches the player filled with silence
    return { ...s, blocks: this.blocks, seqGaps: this.seqGaps, flagged: this.timeline.stats.flagged, restarts: this.timeline.stats.restarts, rate: this.rate };
  }

  close() { this.asp.close(); }
}
