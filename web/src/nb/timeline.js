// The sample-counter bookkeeping of the narrowband audio (api.md 6.4), pure
// (no hamui/media import, for the node tests). See audio.js.
//
// The counter is the time axis. Gaps (the flag, or a counter that skips
// ahead) are AudioStreamPlayer's job: it plays the missing stretch as
// silence (up to its maxGap) at the block's stream time. What is left here
// is the start of a timeline: the first block, a new session, or a counter
// that went backwards (the daemon reopened the session) flushes the buffer.

/**
 * `block({counter, samples, gap, session})` returns
 *   {action: 'push'} | {action: 'restart'} (flush, then push)
 */
export class NbTimeline {
  constructor() {
    this.stats = { blocks: 0, flagged: 0, restarts: 0 };
    this.reset();
  }

  reset() { this.next = null; this.session = null; }

  block({ counter, samples, gap = false, session = null }) {
    this.stats.blocks++;
    if (gap) this.stats.flagged++;
    const expected = this.next;
    const sameSession = session == null || this.session == null || session === this.session;
    this.session = session;
    this.next = counter + samples;
    if (expected == null || !sameSession || counter < expected) { this.stats.restarts++; return { action: 'restart' }; }
    return { action: 'push' };
  }
}
