// FT8 / FT4 decodes of this browser's receiver (decoded here, in a
// WebAssembly worker: src/nb/ft8.js) in HamUI's DecodeList. A click on a
// decode highlights that signal on the overview and the zoom (no retune:
// it is already where it is heard). The receiver card has the on / off /
// mode switch; on phones the same list opens under its S-meter instead.
import { DecodeList } from 'hamui';
import { formatMHz } from '../../freq.js';
import { modeLabel } from '../../nb/tuning.js';
import { el } from '../util.js';

/**
 * A DecodeList fed from the store (ft8.decodes, the history kept by NbFt8);
 * `host` gets the list. Returns {list, destroy}.
 */
export function mountDecodeList(host, store, { compact = false } = {}) {
  const ft8 = store.station.nb.ft8;
  const st = store.state;
  const list = new DecodeList(host, { mode: st.ft8Mode === 'FT4' ? 'FT4' : 'FT8', myCall: st.myCall || '', max: 500, filters: !compact });
  host.classList.add('ps-ft8-list');
  if (ft8.history.length) list.push(ft8.history);
  const sub = () => {
    const w = store.state.nbWant;
    list.setSubtitle(w?.freq_hz ? `${formatMHz(w.freq_hz + store.state.lnbLo, 4)} ${modeLabel(w.mode)}` : '');
  };
  sub();
  const offs = [
    store.on('ft8.decodes', (d) => list.push(d.rows)),
    store.on('ft8.clear', () => list.clear()),
    store.watch(['ft8Mode'], () => { if (store.state.ft8Mode !== 'off') list.setMode(store.state.ft8Mode); }),
    store.watch(['myCall'], () => list.setMyCall(store.state.myCall || '')),
    store.watch(['nbWant', 'lnbLo'], sub),
    list.on('select', (e) => ft8.select(e.detail)),
  ];
  return { list, destroy() { offs.forEach((f) => f()); list.destroy(); } };
}

/** Status text of the decoder. */
export function ft8Status(state) {
  const m = state.ft8Mode, s = state.ft8Stats || {};
  if (m === 'off') return 'off';
  if (state.ft8State === 'loading') return `${m} · loading the decoder…`;
  if (state.ft8State === 'error') return `${m} · error`;
  if (state.ft8State !== 'running') return `${m} · stopped`;
  return [m, `${s.decodes ?? 0} decodes in ${s.slots ?? 0} slots`, s.ms != null ? `${s.ms} ms per slot` : null,
    s.clock === 'arrival' ? 'UTC from arrival times' : s.clock === 'daemon' ? 'UTC from the station stamps' : null].filter(Boolean).join(' · ');
}

export default {
  type: 'nb-decodes',
  title: 'FT8 / FT4 decodes',
  description: 'FT8 or FT4 decoded from your receiver\'s audio, in this browser. Turn it on in the receiver card.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  mount(ctx) {
    const { store, setStatus } = ctx;
    const ft8 = store.station.nb.ft8;
    const host = el('div');
    const off = el('div', { class: 'ps-ft8-off', hidden: true }, [
      el('p', { class: 'ham-muted', text: 'Decoding is off. It runs in this browser on your receiver\'s sound (USB, the 3 kHz filter is best).' }),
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
      err.hidden = s.ft8State !== 'error';
      err.textContent = s.ft8Error ? `The decoder failed: ${s.ft8Error}` : '';
      setStatus(ft8Status(s));
    };
    const offs = [store.watch(['ft8Mode', 'ft8State', 'ft8Error', 'ft8Stats'], render)];
    render();
    return {
      resize: () => true,
      destroy() { offs.forEach((f) => f()); dl.destroy(); },
    };
  },
};
