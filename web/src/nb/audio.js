// Narrowband audio playout (docs/api.md 6.4): the session's 12 kHz int16
// blocks (binary kind 5) into hamui/media's AudioStreamPlayer, with the
// arrival time of each message for its jitter-adaptive buffer target.
//
// The sample counter is the time axis (12000 per second from 0 at nb.open;
// it counts lost samples too). A gap (flag bit 1, or a counter that does not
// continue the previous block) means audio is missing: the block is played
// at its counter position. A short gap (up to `maxFillS`) is filled with
// silence, so the buffer keeps its fill and the stream time stays
// continuous; a longer one (a stall, a ring overrun) or a counter that went
// backwards (a new session) flushes the buffer: playback restarts at the
// target fill. A retune or mode change is no gap.
import { AudioStreamPlayer } from 'hamui/media';
import { NbTimeline } from './timeline.js';

export const NB_AUDIO_DEFAULT_TARGET = 0.08;    // s: the minimum buffer (api.md: 60-100 ms is enough on a LAN)

export class NbAudio {
  /** @param {{target?: number}} o  minimum buffer, s */
  constructor({ target = NB_AUDIO_DEFAULT_TARGET } = {}) {
    this.asp = new AudioStreamPlayer({ target, channels: 2 });
    this.timeline = new NbTimeline();
    this.rate = 12000;
    this.blocks = 0;
    this.bytes = 0;
    this.seqGaps = 0;
    this.lastAt = null;
  }

  static get supported() { return AudioStreamPlayer.supported; }

  /** Start sound (from a click or tap). */
  start() { return this.asp.start(); }
  get running() { return this.asp.running; }
  set volume(v) { this.asp.volume = v; }
  get volume() { return this.asp.volume; }
  set muted(m) { this.asp.muted = m; }
  get muted() { return this.asp.muted; }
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
    if (rate !== this.rate) { this.rate = rate; this.timeline = new NbTimeline({ rate }); }
    const r = this.timeline.block({ counter: f.counter, samples: f.samples, gap: f.nbGap, session: f.session });
    if (r.action === 'restart') this.asp.flush();
    else if (r.action === 'fill') this.asp.push(new Int16Array(r.silence), { rate, channels: 1, time: (f.counter - r.silence) / rate, arrival: false });
    this.asp.push(f.pcm, { rate, channels: 1, time: f.counter / rate, arrival: this.lastAt });
  }

  /** The session ended or changed: the next block starts over. */
  reset() { this.timeline.reset(); this.asp.flush(); }

  stats() {
    const s = this.asp.stats();
    return { ...s, blocks: this.blocks, seqGaps: this.seqGaps, ...this.timeline.stats, rate: this.rate };
  }

  close() { this.asp.close(); }
}
