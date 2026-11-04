// Timeline epochs of the DATV media messages (protocol 1.1, api.md 3.4):
// the daemon counts timelines per slot (offset 48 of kinds 1 and 2). The
// discontinuity flag with the SAME epoch means data was dropped (a queue
// drop in this client, lost TS packets) but the timeline is intact: keep the
// audio playing, resync video at the key frame the server resumes with. A
// NEW epoch means a new timeline: reset both (audio clock, A/V offset,
// decoder). Without epochs (a 1.0 daemon, header length 48) HamUI's
// SyncCore rules apply unchanged (a video discontinuity restarts both).
//
// This adapts the frames before they reach SyncCore (hamui/media), which
// knows no epochs yet (requested upstream): pure, no imports.

export class EpochTracker {
  constructor() {
    this.epoch = null;
    this.stats = { epochs: 0, videoDrops: 0, audioDrops: 0 };
  }

  reset() { this.epoch = null; }

  /**
   * Classify a media message: 'legacy' (no epoch in the header), 'first'
   * (the first epoch seen), 'new' (a new timeline), 'drop' (discontinuity
   * flag, same epoch: data dropped, timeline intact) or 'same'.
   */
  classify(f) {
    if (f.epoch == null) return 'legacy';
    if (this.epoch == null) { this.epoch = f.epoch; this.stats.epochs++; return 'first'; }
    if (f.epoch !== this.epoch) { this.epoch = f.epoch; this.stats.epochs++; return 'new'; }
    return f.discontinuity ? 'drop' : 'same';
  }

  /**
   * Prepare a frame for SyncCore. Returns {frame, resetDecoder}:
   *   'new'  -> core.reset(): both streams wait for the next video key frame
   *             (the core then reports a new timeline: flush audio, reset the decoder);
   *   'drop' -> the flag is removed and the core's jump detection is skipped
   *             for this frame (dropped GOPs may span more than the core's
   *             1 s jump limit), so the timeline and the audio continue;
   *             video: the decoder restarts at this key frame (resetDecoder).
   * @param {'video'|'audio'} kind
   * @param {object} core  hamui/media SyncCore
   */
  adapt(f, kind, core) {
    const c = this.classify(f);
    if (c === 'new') {
      core.reset();
      return { frame: f, resetDecoder: false, epoch: c };
    }
    if (c !== 'drop') return { frame: f, resetDecoder: false, epoch: c };
    if (kind === 'video') {
      this.stats.videoDrops++;
      core.lastVideo = null;
      return { frame: { ...f, discontinuity: false }, resetDecoder: true, epoch: c };
    }
    this.stats.audioDrops++;
    core.lastAudioEnd = null;
    return { frame: { ...f, discontinuity: false }, resetDecoder: false, epoch: c };
  }
}
