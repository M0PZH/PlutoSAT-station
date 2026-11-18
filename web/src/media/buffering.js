// Playback buffer policy. Automatic keeps the original jitter-adaptive
// audio buffer (at least 120 ms) and a 120 ms arrival clock for silent
// video; Custom uses one fixed target (40..3000 ms) for both, without
// adaptive increases.
export function bufferPolicy(mode = 'auto', seconds = 0.12) {
  const custom = mode === 'custom';
  const target = Math.max(0.04, Math.min(3, Number(seconds) || 0.12));
  return { mode: custom ? 'custom' : 'auto', adaptive: !custom,
    audio: custom ? target : 0.12, video: custom ? target : 0.12 };
}
