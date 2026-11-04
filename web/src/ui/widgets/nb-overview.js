// The narrowband overview: spectrum + waterfall of the 600 kS/s overview
// channel (nb.spectrum, 146 Hz bins, 30 fps) with the QO-100 NB band plan
// strip, this browser's receiver (dial and passband, highlighted) and the
// other users' receivers (dimmed markers). Click or press-and-drag tunes:
// the clicked signal lands at the mode's pitch (USB: dial = click - 1 kHz,
// LSB: + 1 kHz, CW: the carrier itself).
import { Panadapter } from 'hamui';
import { spectrumRange } from '../../api/frames.js';
import { qo100Narrowband } from '../../nb/bandplan.js';
import { dialForClick, rfPassband, DEFAULT_SSB_PITCH, modeLabel } from '../../nb/tuning.js';
import { formatMHz } from '../../freq.js';
import { el } from '../util.js';
import { otherReceivers } from './nb-common.js';

export default {
  type: 'nb-overview',
  title: 'Narrowband transponder',
  description: 'The 600 kHz narrowband overview with the band plan and everyone\'s receivers. Click a signal to listen.',
  sizes: ['M', 'L', 'XL'],
  size: 'XL',
  flush: true,
  options: [
    { key: 'colormap', type: 'select', label: 'Waterfall colours', default: 'theme', choices: [
      { value: 'theme', label: 'Theme' }, { value: 'viridis', label: 'Viridis' }, { value: 'inferno', label: 'Inferno' },
      { value: 'turbo', label: 'Turbo' }, { value: 'gray', label: 'Grey' }] },
    { key: 'split', type: 'range', label: 'Spectrum height', min: 25, max: 75, step: 5, unit: '%', default: 50 },
    { key: 'minDb', type: 'number', label: 'Spectrum floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -125 },
    { key: 'maxDb', type: 'number', label: 'Spectrum top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -65 },
    { key: 'wfMinDb', type: 'number', label: 'Waterfall floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -110 },
    { key: 'wfMaxDb', type: 'number', label: 'Waterfall top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -75 },
    { key: 'plan', type: 'toggle', label: 'Band plan strip', default: true },
    { key: 'others', type: 'toggle', label: 'Other users\' receivers', default: true },
  ],
  mount(ctx) {
    const { store, options: o, setStatus } = ctx;
    const station = store.station, nb = station.nb;
    const host = el('div', { class: 'ps-pan ps-nb-pan' });
    host.style.setProperty('--ps-split', `${o.split}%`);
    ctx.el.append(host);
    const st = store.state;
    const centre = (st.nbConfig?.centre_hz ?? 739.75e6) + st.lnbLo;
    const pan = new Panadapter(host, {
      centerHz: centre, spanHz: st.nbConfig?.span_hz ?? 600e3, minSpan: 3e3, tuneStep: 10,
      minDb: o.minDb, maxDb: o.maxDb, wfMinDb: o.wfMinDb, wfMaxDb: o.wfMaxDb, dbStep: 10,
      channels: o.plan ? qo100Narrowband : null,
      dragTune: 'press',
      spectrum: { averaging: 0.6, peakHold: false },
      waterfall: { colormap: o.colormap, rows: 400 },
      label: 'Narrowband overview',
    });
    host.psPan = pan;      // for the e2e test (view geometry)

    // 4096 bins = 146 Hz each; fewer on small screens (the server keeps the max of adjacent bins)
    const bins = () => (host.clientWidth * (devicePixelRatio || 1) > 1800 ? 4096 : 2048);
    let curBins = bins();
    const want = (b) => station.want(['nb.spectrum'], { 'nb.spectrum': { bins: b, format: 'u8' } });
    let release = want(curBins);
    const ro = new ResizeObserver(() => {
      const b = bins();
      if (b !== curBins) { curBins = b; release(); release = want(b); }
    });
    ro.observe(host);

    let frames = 0, fpsAt = performance.now(), fps = 0;
    const offs = [store.on('nb.spectrum', (f) => {
      pan.push(f.db, spectrumRange(f, store.state.lnbLo));
      frames++;
    })];
    const statusTimer = setInterval(() => {
      const t = performance.now();
      fps = (frames * 1000) / (t - fpsAt); frames = 0; fpsAt = t;
      status();
    }, 2000);

    function status() {
      const c = store.state.nbConfig, tbl = store.state.nbTable;
      const parts = [];
      if (c?.downlink_centre_hz) parts.push(`${formatMHz(c.downlink_centre_hz)} ± 0.3 MHz`);
      if (tbl) parts.push(`${tbl.channels_free ?? '?'} of ${tbl.channels ?? 4} receivers free`);
      parts.push(`${fps.toFixed(0)} fps`);
      setStatus(parts.join(' · '));
    }

    // this browser's receiver: dial and passband; the others as dimmed markers
    function sync() {
      const s = store.state, w = s.nbWant, lnb = s.lnbLo;
      const on = !!s.nbSession;
      if (w?.freq_hz) {
        pan.setDial(w.freq_hz + lnb);
        pan.setPassband(rfPassband(w.mode, w.filter_hz, w.cw_pitch_hz));
      } else { pan.setDial(null); pan.setPassband(null); }
      host.classList.toggle('is-idle', !on);
      const marks = o.others ? otherReceivers(s).map((r) => ({
        hz: (r.passband[0] + r.passband[1]) / 2 + lnb, width: r.passband[1] - r.passband[0],
        color: 'fg-faint', dashed: true, label: `${r.name} ${modeLabel(r.mode)}`,
      })) : [];
      pan.setMarkers(marks);
      status();
    }

    pan.on('tune', (e) => {
      e.preventDefault();
      if (e.detail.source === 'channel') return;     // handled below
      const s = store.state;
      const ifHz = e.detail.hz - s.lnbLo;
      nb.set({ freq_hz: dialForClick(ifHz, s.nbWant.mode, { ssbPitch: s.ssbPitch ?? DEFAULT_SSB_PITCH }) });
    });
    // a beacon / reserved channel on the plan strip: its mode, the carrier at the pitch
    pan.on('channel', (e) => {
      e.preventDefault();
      const s = store.state, ch = e.detail.channel;
      const mode = ch?.data?.mode ?? s.nbWant.mode;
      nb.set({ mode, freq_hz: dialForClick(e.detail.hz - s.lnbLo, mode, { ssbPitch: s.ssbPitch ?? DEFAULT_SSB_PITCH }) });
    });

    offs.push(store.watch(['nbWant', 'nbSession', 'nbTable', 'lnbLo', 'client'], sync));
    offs.push(store.watch(['nbConfig'], () => status()));
    sync();
    return {
      update(n) {
        host.style.setProperty('--ps-split', `${n.split}%`);
        pan.waterfall.setColormap(n.colormap);
        pan.spectrum.setLevels(Math.min(n.minDb, n.maxDb - 10), n.maxDb);
        pan.waterfall.setLevels(Math.min(n.wfMinDb, n.wfMaxDb - 5), n.wfMaxDb);
        pan.setChannels(n.plan ? qo100Narrowband : null);
        o.others = n.others;
        sync();
      },
      resize: () => true,
      destroy() { offs.forEach((f) => f()); clearInterval(statusTimer); release(); ro.disconnect(); pan.destroy(); },
    };
  },
};
