// Small DOM helpers for the widgets.
import { toast } from 'hamui';

/** el('div', {class: 'x', onclick}, [children]) */
export function el(tag, attrs = {}, children = []) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'text') e.textContent = v;
    else if (k === 'html') e.innerHTML = v;
    else if (k.startsWith('on') && typeof v === 'function') e.addEventListener(k.slice(2), v);
    else if (k in e && typeof v !== 'string') e[k] = v;
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const c of [].concat(children)) {
    if (c == null || c === false) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return e;
}

/** A key/value grid (rows [key, label, tooltip?]); returns {root, set(key, value, tone?)}. */
export function kvGrid(rows, cls = '') {
  const root = el('dl', { class: `ps-kv ${cls}` });
  const cells = {};
  for (const [key, label, title] of rows) {
    const dd = el('dd', { text: '—' });
    cells[key] = dd;
    root.append(el('dt', { text: label, title }), dd);
  }
  return {
    root,
    set(key, value, tone) {
      const dd = cells[key];
      if (!dd) return;
      const t = value == null || value === '' ? '—' : String(value);
      if (dd.textContent !== t) dd.textContent = t;
      if ((dd.dataset.tone || '') !== (tone || '')) dd.dataset.tone = tone || '';
    },
  };
}

export function showError(err, title = 'Request failed') {
  console.warn(title, err);
  toast({ title, body: err?.message || String(err), tone: 'error', timeout: 6000 });
}

export const fmt = (v, d = 1, unit = '') => (v == null || !Number.isFinite(v) ? '—' : `${v.toFixed(d)}${unit ? ' ' + unit : ''}`);

/** The slot-specific store keys for the selected slot. */
export function slotKeys(store) {
  const n = store.state.slot;
  return { n, rx: `rx${n}`, status: `status${n}`, media: `media${n}` };
}
