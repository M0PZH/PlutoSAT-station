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

// Add a newly shipped widget once to existing saved layouts. Record the
// upgrade separately so removing the card afterwards remains the user's choice.
export function addWidgetOnce(storageKey, widget, { after, size = 'M' } = {}, storage) {
  const marker = `${storageKey}:added:${widget}:1`;
  try {
    storage ??= globalThis.localStorage;
    if (storage?.getItem(marker)) return;
    const raw = storage?.getItem(storageKey);
    if (raw) {
      const layout = JSON.parse(raw);
      if (!Array.isArray(layout?.items)) return;
      if (!layout.items.some(item => item.type === widget)) {
        const index = layout.items.findIndex(item => item.type === after);
        layout.items.splice(index < 0 ? 0 : index + 1, 0, { id: `${widget}-default`, type: widget, size });
        storage.setItem(storageKey, JSON.stringify(layout));
      }
    }
    storage?.setItem(marker, '1');
  } catch { /* Dashboard handles unavailable storage and corrupt layouts. */ }
}
