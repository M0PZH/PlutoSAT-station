// FT8 / FT4 decodes of this browser's receiver (decoded here, in a
// WebAssembly worker: src/nb/ft8.js) in HamUI's DecodeList; while that
// decoder is off, the daemon's background decoder's (if it runs; the card
// says which one is shown: src/nb/ft8-status.js). A click on a
// decode highlights that signal on the overview and the zoom (no retune:
// it is already where it is heard). The receiver card has the on / off /
// mode switch; on phones the same list opens under its S-meter instead.
import { DecodeList } from 'hamui';
import { formatMHz } from '../../freq.js';
import { modeLabel } from '../../nb/tuning.js';
import { el } from '../util.js';
import { ft8Status, ft8OffText, listSubtitle, showsDaemon, daemonDecoder } from '../../nb/ft8-status.js';

export { ft8Status };

/**
 * HamUI's DecodeList.select() (a click on a row, the arrow keys) brings the
 * row into view with scrollIntoView(), which scrolls every scrolling
 * ancestor: the page jumped with it. Keep the list's own scrolling and put
 * the page back. (A workaround until HamUI scrolls only the list body.)
 */
function keepPageScroll(list) {
  const select = list.select.bind(list);
  list.select = (d, opts) => {
    const se = document.scrollingElement, x = se?.scrollLeft ?? 0, y = se?.scrollTop ?? 0;
    const r = select(d, opts);
    if (se && (se.scrollLeft !== x || se.scrollTop !== y)) { se.scrollLeft = x; se.scrollTop = y; }
    return r;
  };
}

/**
 * A DecodeList fed from the store (ft8.decodes, the history kept by NbFt8);
 * `host` gets the list. Returns {list, destroy}.
 */
export function mountDecodeList(host, store, { compact = false } = {}) {
  const ft8 = store.station.nb.ft8;
  const st = store.state;
  const list = new DecodeList(host, { mode: st.ft8Mode === 'FT4' ? 'FT4' : 'FT8', myCall: st.myCall || '', max: 500, filters: !compact });
  host.classList.add('ps-ft8-list');
  keepPageScroll(list);
  if (ft8.history.length) list.push(ft8.history);
  const sub = () => {
    const s = store.state, w = s.nbWant;
    list.setSubtitle(listSubtitle(s, w?.freq_hz ? `${formatMHz(w.freq_hz + s.lnbLo, 4)} ${modeLabel(w.mode)}` : ''));
    // the daemon's decodes in its mode (FT4: 7.5 s slots)
    if (showsDaemon(s)) list.setMode(daemonDecoder(s).mode);
  };
  sub();
  const offs = [
    store.on('ft8.decodes', (d) => list.push(d.rows)),
    store.on('ft8.clear', () => list.clear()),
    store.watch(['ft8Mode'], () => { if (store.state.ft8Mode !== 'off') list.setMode(store.state.ft8Mode); }),
    store.watch(['myCall'], () => list.setMyCall(store.state.myCall || '')),
    store.watch(['nbWant', 'lnbLo', 'ft8Mode', 'ft8Daemon'], sub),
    list.on('select', (e) => ft8.select(e.detail)),
  ];
  return { list, destroy() { offs.forEach((f) => f()); list.destroy(); } };
}

export default {
  type: 'nb-decodes',
  title: 'FT8 / FT4 decodes',
  description: 'FT8 or FT4 decoded from your receiver\'s audio, in this browser (turn it on in the receiver card), or the station\'s background decoder while that is off.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  mount(ctx) {
    const { store, setStatus } = ctx;
    const ft8 = store.station.nb.ft8;
    const host = el('div');
    let offText;
    const off = el('div', { class: 'ps-ft8-off', hidden: true }, [
      offText = el('p', { class: 'ham-muted' }),
      el('div', { class: 'ps-form-actions' }, [
        el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary', type: 'button', text: 'Decode FT8', onclick: () => ft8.setMode('FT8') }),
        el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Decode FT4', onclick: () => ft8.setMode('FT4') }),
      ]),
    ]);
    const err = el('p', { class: 'ps-ft8-err', hidden: true, role: 'status' });
    ctx.el.append(off, err, host);
    const dl = mountDecodeList(host, store);
    const render = () => {
      const s = store.state;
      off.hidden = s.ft8Mode !== 'off';
      offText.textContent = ft8OffText(s);
      err.hidden = s.ft8State !== 'error';
      err.textContent = s.ft8Error ? `The decoder failed: ${s.ft8Error}` : '';
      setStatus(ft8Status(s));
    };
    const offs = [store.watch(['ft8Mode', 'ft8State', 'ft8Error', 'ft8Stats', 'ft8Daemon', 'lnbLo'], render)];
    render();
    return {
      resize: () => true,
      destroy() { offs.forEach((f) => f()); dl.destroy(); },
    };
  },
};
