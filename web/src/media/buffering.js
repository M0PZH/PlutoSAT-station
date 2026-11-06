// Automatic preserves the original jitter-adaptive audio and arrival clock.
export function bufferPolicy(mode = 'auto', seconds = 0.12) {
  const custom = mode === 'custom';
  const target = Math.max(0.04, Math.min(3, Number(seconds) || 0.12));
  return { mode: custom ? 'custom' : 'auto', adaptive: !custom,
    audio: custom ? target : 0.12, video: custom ? target : 0.08 };
}
