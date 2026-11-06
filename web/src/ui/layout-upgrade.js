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
