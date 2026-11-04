// The zoom of this browser's receiver: spectrum + waterfall of its 48 kHz
// nbiq channel (nb.zoom, 11.7 Hz bins, 11.7 fps, computed on the ARM).
// Fine tuning: drag anywhere (the dial follows the drag), the mouse wheel
// or two-finger scroll (10 Hz steps in CW, 50 Hz in SSB; with Shift x10;
// Ctrl + wheel zooms), arrow keys; a click puts the clicked signal at the
// mode's pitch.
import { Panadapter } from 'hamui';
import { spectrumRange } from '../../api/frames.js';
import { dialForClick, rfPassband, fineStep, DEFAULT_SSB_PITCH, modeLabel } from '../../nb/tuning.js';
import { el } from '../util.js';
import { otherReceivers } from './nb-common.js';

export default {
  type: 'nb-zoom',
  title: 'Receiver zoom',
  description: 'Your receiver\'s 48 kHz channel in detail. Drag or scroll to fine-tune.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  flush: true,
  options: [
    { key: 'colormap', type: 'select', label: 'Waterfall colours', default: 'theme', choices: [
      { value: 'theme', label: 'Theme' }, { value: 'viridis', label: 'Viridis' }, { value: 'inferno', label: 'Inferno' },
      { value: 'turbo', label: 'Turbo' }, { value: 'gray', label: 'Grey' }] },
    { key: 'split', type: 'range', label: 'Spectrum height', min: 25, max: 75, step: 5, unit: '%', default: 45 },
    { key: 'minDb', type: 'number', label: 'Spectrum floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -135 },
    { key: 'maxDb', type: 'number', label: 'Spectrum top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -75 },
    { key: 'wfMinDb', type: 'number', label: 'Waterfall floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -126 },
    { key: 'wfMaxDb', type: 'number', label: 'Waterfall top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -92 },
    { key: 'span', type: 'select', label: 'Initial span', default: '12000', choices: [
      { value: '6000', label: '6 kHz' }, { value: '12000', label: '12 kHz' }, { value: '24000', label: '24 kHz' }, { value: '48000', label: '48 kHz (all)' }] },
  ],
  mount(ctx) {
    const { store, options: o, setStatus } = ctx;
    const station = store.station, nb = station.nb;
    const host = el('div', { class: 'ps-pan ps-nb-pan' });
    host.style.setProperty('--ps-split', `${o.split}%`);
    const msg = el('div', { class: 'ps-pan-msg', hidden: true });
    ctx.el.append(host, msg);
    const st = store.state;
    const centre = (st.nbSession?.channel_centre_hz || st.nbWant.freq_hz || st.nbConfig?.centre_hz || 739.75e6) + st.lnbLo;
    const pan = new Panadapter(host, {
      centerHz: centre, spanHz: 48e3, minSpan: 600, tuneStep: 1,
      minDb: o.minDb, maxDb: o.maxDb, wfMinDb: o.wfMinDb, wfMaxDb: o.wfMaxDb, dbStep: 10,
      dragTune: 'always',
      spectrum: { averaging: 0.7, peakHold: false },
      waterfall: { colormap: o.colormap, rows: 240 },
      label: 'Receiver zoom',
    });
    host.psPan = pan;      // for the e2e test (view geometry)
    let zoomed = false;
    const setSpan = () => {
      const span = +o.span;
      if (span >= 48e3) { pan.view.reset(); return; }
      const d = (store.state.nbWant.freq_hz ?? 0) + store.state.lnbLo;
      const pb = rfPassband(store.state.nbWant.mode, store.state.nbWant.filter_hz);
      pan.view.set({ start: d + (pb[0] + pb[1]) / 2 - span / 2, span });
    };

    let release = null;
    const subscribe = (on) => {
      if (on && !release) release = station.want(['nb.zoom'], { 'nb.zoom': { bins: 4096, format: 'u8' } });
      if (!on && release) { release(); release = null; }
    };

    const offs = [store.on('nb.zoom', (f) => {
      const s = store.state.nbSession;
      if (!s || f.source !== 16 + s.channel) return;
      pan.push(f.db, spectrumRange(f, store.state.lnbLo));
      if (!zoomed) { zoomed = true; setSpan(); }
    })];

    function sync() {
      const s = store.state, w = s.nbWant, lnb = s.lnbLo;
      const on = !!s.nbSession;
      subscribe(on);
      if (w?.freq_hz) {
        pan.setDial(w.freq_hz + lnb);
        pan.setPassband(rfPassband(w.mode, w.filter_hz, w.cw_pitch_hz));
        if (zoomed) pan.view.reveal(w.freq_hz + lnb, 0.1);    // keep the dial in view while tuning
      }
      pan.setMarkers(otherReceivers(s).map((r) => ({
        hz: (r.passband[0] + r.passband[1]) / 2 + lnb, width: r.passband[1] - r.passband[0], color: 'fg-faint', dashed: true, label: `${r.name} ${modeLabel(r.mode)}`,
      })));
      msg.hidden = on;
      msg.textContent = on ? '' : s.nbState === 'opening' ? 'Opening the receiver…' : 'No receiver open';
      const sess = s.nbSession;
      setStatus(sess ? `channel ${sess.channel} · offset ${((sess.tune_hz ?? 0) / 1e3).toFixed(2)} kHz${sess.recentres ? ` · moved ${sess.recentres}×` : ''}` : '');
    }

    pan.on('tune', (e) => {
      e.preventDefault();
      const s = store.state;
      const hz = e.detail.hz - s.lnbLo;
      // a drag moves the dial with the pointer; a click puts the clicked signal at the pitch
      nb.set({ freq_hz: e.detail.source === 'drag' ? hz : dialForClick(hz, s.nbWant.mode, { ssbPitch: s.ssbPitch ?? DEFAULT_SSB_PITCH, step: 1 }) });
    });

    // wheel / two-finger scroll: fine tuning (Ctrl + wheel and pinch still zoom)
    let acc = 0;
    const onWheel = (e) => {
      if (e.ctrlKey || e.metaKey) return;
      e.preventDefault();
      e.stopPropagation();
      const d = (Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? e.deltaY : e.deltaX) * (e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 400 : 1);
      acc += d;
      const n = Math.trunc(acc / 40);
      if (!n) return;
      acc -= n * 40;
      const w = store.state.nbWant;
      nb.set({ freq_hz: w.freq_hz - n * fineStep(w.mode, e.shiftKey) });
    };
    host.addEventListener('wheel', onWheel, { capture: true, passive: false });
    const onKey = (e) => {
      if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
      e.preventDefault();
      const w = store.state.nbWant;
      nb.set({ freq_hz: w.freq_hz + (e.key === 'ArrowUp' ? 1 : -1) * fineStep(w.mode, e.shiftKey) });
    };
    host.addEventListener('keydown', onKey, { capture: true });

    offs.push(store.watch(['nbWant', 'nbSession', 'nbState', 'nbTable', 'lnbLo'], sync));
    offs.push(store.on('nb.reset', () => { zoomed = false; }));
    sync();
    return {
      update(n) {
        host.style.setProperty('--ps-split', `${n.split}%`);
        pan.waterfall.setColormap(n.colormap);
        pan.spectrum.setLevels(Math.min(n.minDb, n.maxDb - 10), n.maxDb);
        pan.waterfall.setLevels(Math.min(n.wfMinDb, n.wfMaxDb - 5), n.wfMaxDb);
        if (n.span !== o.span) { o.span = n.span; setSpan(); }
      },
      resize: () => true,
      destroy() { offs.forEach((f) => f()); subscribe(false); host.removeEventListener('wheel', onWheel, { capture: true }); pan.destroy(); },
    };
  },
};
