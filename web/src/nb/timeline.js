// The sample-counter bookkeeping of the narrowband audio (api.md 6.4), pure
// (no hamui/media import, for the node tests). See audio.js.

/**
 * The counter bookkeeping, pure (for the tests).
 * `block({counter, samples, gap, session})` returns
 *   {action: 'push'} | {action: 'fill', silence: n} (push n zero samples first) | {action: 'restart'} (flush, then push)
 */
export class NbTimeline {
  constructor({ rate = 12000, maxFillS = 0.25 } = {}) {
    this.rate = rate;
    this.maxFill = Math.round(maxFillS * rate);
    this.stats = { blocks: 0, gaps: 0, silence: 0, restarts: 0 };
    this.reset();
  }

  reset() { this.next = null; this.session = null; }

  block({ counter, samples, gap = false, session = null }) {
    this.stats.blocks++;
    const expected = this.next;
    const sameSession = session == null || this.session == null || session === this.session;
    this.session = session;
    this.next = counter + samples;
    if (expected == null || !sameSession) { this.stats.restarts++; return { action: 'restart' }; }
    const missing = counter - expected;
    if (missing === 0 && !gap) return { action: 'push' };
    this.stats.gaps++;
    if (missing === 0) return { action: 'push' };          // flagged, nothing missing on our side (e.g. the first block)
    if (missing > 0 && missing <= this.maxFill) { this.stats.silence += missing; return { action: 'fill', silence: missing }; }
    this.stats.restarts++;
    return { action: 'restart' };
  }
}
