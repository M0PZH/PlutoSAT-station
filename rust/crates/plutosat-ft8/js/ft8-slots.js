// Slot cutting for ft8-worker.js (pure, no wasm: for the tests).
//
// Audio blocks arrive with the UTC time (s) of their first sample. Every
// sample is placed by its time into the buffer of its slot (FT8 slots
// start at UTC seconds divisible by 15, FT4 by 7.5); a slot's buffer is
// handed to `onSlot` once its last sample is written (or the stream moved
// on to a later slot). All slot arithmetic is in integer sample numbers:
//
//   n = round(time x rate)              the sample number since the epoch
//   boundary(k) = floor(k x D / 2)      D = 2 x period x rate, an integer
//                                       for integer rates (two slots)
//
// Both stay below 2^53 at Unix-epoch times (1.8e9 s x 192 kHz = 3.5e14),
// so a boundary is exact: a time stamp a few ulp before a boundary (time
// sums at 1.7e9 s resolve only 0.24 µs) still lands on its sample, and no
// slot is opened twice. Time stamps relative to any multiple of the period
// (e.g. UTC midnight) work the same.
//
// Blocks are expected to be contiguous: a time stamp within `tolerance`
// (s) of the end of the previous block is taken as contiguous (jitter of
// the stamps does not move the stream). Beyond that the block goes where
// its time says:
//   * later: the gap is silence (in the slot, or the slot is finished and a
//     later one opened);
//   * earlier, up to `maxBack` (s): the samples overwrite the current
//     slot from that position; samples of an earlier slot (one already
//     handed over) are dropped;
//   * earlier by more than `maxBack` (the clock was set back): the current
//     slot is finished and the stream starts over at the new time.

export class SlotCollector {
  /**
   * @param {object} o
   * @param {number} o.period  slot length, s (15 or 7.5)
   * @param {(s: {slot: number, samples: Float32Array, sampleRate: number}) => void} o.onSlot
   * @param {number} [o.tolerance]  s
   * @param {number} [o.maxBack]  s
   */
  constructor({ period, onSlot, tolerance = 0.01, maxBack = 2 }) {
    this.period = period;
    this.onSlot = onSlot;
    this.tolerance = tolerance;
    this.maxBack = maxBack;
    this.rate = 0;
    this.reset();
  }

  /** Forget everything (nothing is handed over). */
  reset() {
    this.cur = null;        // {k, start, len, buf, w, any}
    this.next = null;       // sample number expected next
    this.lastDone = null;   // k of the last slot handed over
  }

  boundary(k) {
    return Math.floor((k * this.twoSlots) / 2);
  }

  /** Slot number of sample number n. */
  slotOf(n) {
    let k = Math.floor((2 * n) / this.twoSlots);
    while (this.boundary(k + 1) <= n) k++;
    while (this.boundary(k) > n) k--;
    return k;
  }

  /** Slot start time (s) of slot number k. */
  slotTime(k) {
    return k * this.period;
  }

  /**
   * @param {Float32Array} samples
   * @param {number} sampleRate
   * @param {number} time  UTC (s) of samples[0]
   */
  push(samples, sampleRate, time) {
    if (sampleRate !== this.rate) {
      // a new rate: what was collected is handed over, the stream starts over
      this.flush();
      this.rate = sampleRate;
      this.twoSlots = Math.round(2 * this.period * sampleRate);
    }
    let n = Math.round(time * sampleRate);
    if (this.next !== null) {
      const d = n - this.next;
      if (Math.abs(d) <= this.tolerance * sampleRate) n = this.next;
      else if (d < -this.maxBack * sampleRate) {
        this._finish();
        this.lastDone = null;
      }
    }
    let off = 0;
    while (off < samples.length) {
      const a = n + off;
      const k = this.slotOf(a);
      // nothing goes into a slot before the current one or one handed over
      const floorK = this.cur ? this.cur.k : this.lastDone !== null ? this.lastDone + 1 : -Infinity;
      if (k < floorK) {
        off += Math.min(samples.length - off, this.boundary(floorK) - a);
        continue;
      }
      if (!this.cur || k !== this.cur.k) {
        this._finish();
        const start = this.boundary(k);
        const len = this.boundary(k + 1) - start;
        this.cur = { k, start, len, buf: new Float32Array(len), w: 0, any: false };
      }
      const c = this.cur;
      const pos = a - c.start;
      // a gap: silence (the buffer may hold samples from before a step back)
      if (pos > c.w) c.buf.fill(0, c.w, pos);
      const m = Math.min(samples.length - off, c.len - pos);
      c.buf.set(samples.subarray(off, off + m), pos);
      c.w = pos + m;
      c.any = true;
      off += m;
      if (c.w >= c.len) this._finish();
    }
    this.next = n + samples.length;
  }

  /** Hand over what has been collected of the current slot now and forget the position. */
  flush() {
    this._finish();
    this.next = null;
    this.lastDone = null;
  }

  _finish() {
    const c = this.cur;
    this.cur = null;
    if (!c || !c.any) return;
    c.buf.fill(0, c.w);
    this.lastDone = c.k;
    this.onSlot({ slot: this.slotTime(c.k), samples: c.buf, sampleRate: this.rate });
  }
}
