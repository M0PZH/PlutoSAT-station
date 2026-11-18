// Upgrades of saved dashboard layouts (localStorage) for options added later.

const BUFFERED = ['datv-video', 'tx-preview'];
const DEFAULT_AUDIO_TARGET = 120;

/**
 * Playback buffering (Automatic / Custom) came after the plain "Playback
 * buffer" option, which always applied. A saved video card with its own
 * buffer but no mode keeps that buffer: it becomes Custom with that value
 * (Automatic would ignore it). Returns true when the layout changed.
 */
export function migrateBufferMode(storageKey, storage) {
  try {
    storage ??= globalThis.localStorage;
    const raw = storage?.getItem(storageKey);
    if (!raw) return false;
    const layout = JSON.parse(raw);
    if (!Array.isArray(layout?.items)) return false;
    let changed = false;
    for (const item of layout.items) {
      const o = item?.options;
      if (!BUFFERED.includes(item?.type) || !o || 'bufferMode' in o) continue;
      if (Number.isFinite(o.audioTarget) && o.audioTarget !== DEFAULT_AUDIO_TARGET) {
        o.bufferMode = 'custom';
        changed = true;
      }
    }
    if (changed) storage.setItem(storageKey, JSON.stringify(layout));
    return changed;
  } catch { return false; /* the Dashboard handles unavailable storage and corrupt layouts */ }
}
