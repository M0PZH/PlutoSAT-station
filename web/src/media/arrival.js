// The video clock without audio (hamui/media's ArrivalClock), with a late
// frame caught up without a visible freeze.
//
// ArrivalClock answers a late access unit by raising its delay at once by
// the lateness plus its whole jitter margin (`target`, 80 ms): the picture
// stands still for that long (with the frame interval, ~150-200 ms at
// 20 fps). With the H.264 / H.265 key frames of desktop browsers, the
// frames behind every key frame arrive in a burst after a gap of half a
// second or more, and a remote link adds jitter on top, so a frame now and
// then comes in later than the margin: a periodic ~150 ms freeze (measured
// with test/e2e/stutter.mjs). Here only the lateness and `immediate`
// (decoding) are taken at once; the rest of the margin comes in as a slew
// of at most `slew` (4 %) of the elapsed time: slightly slower motion for
// a second or two, which nobody sees, instead of a freeze.
//
// A mixin over hamui/media's class (so that the node tests take it from the
// HamUI source): const SmoothArrivalClock = smoothArrival(ArrivalClock).

export const smoothArrival = (ArrivalClock) => class SmoothArrivalClock extends ArrivalClock {
  constructor({ immediate = 0.02, slew = 0.04, ...o } = {}) {
    super(o);
    this.immediate = immediate;
    this.slew = slew;
    this.pending = 0;
  }

  reset() { super.reset(); this.pending = 0; }

  align(ticks, now) { super.align(ticks, now); this.pending = 0; }

  arrive(decodeTicks, now) {
    // the margin still owed, slewed in over the time since the last arrival
    if (this.pending > 0 && this.delay != null && this.lastNow != null) {
      const step = Math.min(this.pending, this.slew * Math.max(0, now - this.lastNow));
      this.delay += step;
      this.pending -= step;
    }
    const before = this.delay;
    const trims = this.stats.trims;
    const slack = super.arrive(decodeTicks, now);
    if (before != null && this.stats.trims !== trims) {
      // Recover excess buffering at the bounded clock rate, never skip a burst of frames.
      this.delay = before;
      this.adj = this.maxRatio;
    }
    if (slack < 0 && before != null) {
      const jump = this.delay - before;
      const keep = Math.min(jump, -slack + this.immediate);
      this.delay = before + keep;
      this.pending = Math.min(this.target, this.pending + jump - keep);
    }
    return slack;
  }
};
