// Wideband spectrum + waterfall of the QO-100 wideband transponder with the
// HamUI channel strip. Clicking a channel tunes the selected slot to it
// (frequency and symbol rate); clicking the spectrum moves the slot's
// frequency and keeps its symbol rate.
import { Panadapter, bandplans } from 'hamui';
import { spectrumRange, requestBins } from '../../api/frames.js';
import { offsetFor, downlinkOfSlot, checkSymRate, formatSymRate, formatMHz } from '../../freq.js';
import { el, showError, slotKeys } from '../util.js';

const PLAN = { ...bandplans.qo100Wideband, select: 'rx' };   // receive only in M3

export default {
  type: 'datv-spectrum',
  title: 'Wideband spectrum',
  description: 'QO-100 wideband transponder with the channel strip. Click a channel or a carrier to tune the receiver.',
  sizes: ['L', 'XL'],
  size: 'XL',
  flush: true,
  options: [
    { key: 'colormap', type: 'select', label: 'Waterfall colours', default: 'theme', choices: [
      { value: 'theme', label: 'Theme' }, { value: 'viridis', label: 'Viridis' }, { value: 'inferno', label: 'Inferno' },
      { value: 'turbo', label: 'Turbo' }, { value: 'gray', label: 'Grey' }] },
    { key: 'split', type: 'range', label: 'Spectrum height', min: 30, max: 75, step: 5, unit: '%', default: 55 },
    { key: 'minDb', type: 'number', label: 'Spectrum floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -110 },
    { key: 'maxDb', type: 'number', label: 'Spectrum top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -40 },
    { key: 'wfMinDb', type: 'number', label: 'Waterfall floor', unit: 'dBFS', min: -160, max: 0, step: 1, default: -102 },
    { key: 'wfMaxDb', type: 'number', label: 'Waterfall top', unit: 'dBFS', min: -160, max: 0, step: 1, default: -55 },
    { key: 'channels', type: 'toggle', label: 'Channel strip', default: true },
  ],
  mount(ctx) {
    const { store, options: o, setStatus } = ctx;
    const station = store.station;
    const host = el('div', { class: 'ps-pan' });
    host.style.setProperty('--ps-split', `${o.split}%`);
    ctx.el.append(host);
    const st = store.state;
    const lo = st.radio?.rx_lo_hz ?? 739.75e6;
    const span = st.info?.adc_rate_hz ?? 12e6;
    const pan = new Panadapter(host, {
      centerHz: lo + st.lnbLo, spanHz: span, minSpan: 100e3, tuneStep: 1000,
      minDb: o.minDb, maxDb: o.maxDb, wfMinDb: o.wfMinDb, wfMaxDb: o.wfMaxDb, dbStep: 10,
      channels: o.channels ? PLAN : null,
      spectrum: { averaging: 0.5, peakHold: false },
      waterfall: { colormap: o.colormap, rows: 300 },
      label: 'Wideband spectrum',
    });

    host.psPan = pan;      // for the e2e test (view geometry, bins)

    // spectrum frames: fewer bins on small screens (the server takes the max
    // of adjacent bins), at most the transform length (512..4096); every
    // frame carries its own bin count and range, which is what is drawn
    const bins = () => requestBins(host.clientWidth * (devicePixelRatio || 1) > 1600 ? 2048 : 1024, store.state.spectrumCfg?.bins);
    let curBins = bins();
    let release = station.want(['spectrum'], { spectrum: { bins: curBins, format: 'u8' } });
    const rewant = () => {
      const b = bins();
      if (b !== curBins) { curBins = b; release(); release = station.want(['spectrum'], { spectrum: { bins: b, format: 'u8' } }); }
    };
    const ro = new ResizeObserver(rewant);
    ro.observe(host);

    let flagsShown = '';
    const offSpec = store.on('spectrum', (f) => {
      pan.push(f.db, spectrumRange(f, store.state.lnbLo));
      const flags = [f.simulated ? 'sim' : '', f.overflow ? 'FFT overflow' : '', f.saturated ? 'ADC saturated' : ''].filter(Boolean).join(' · ');
      if (flags !== flagsShown) { flagsShown = flags; status(); }
    });

    const status = () => {
      const r = store.state.radio;
      setStatus([r ? `LO ${formatMHz(r.rx_lo_hz + store.state.lnbLo)} MHz` : '', flagsShown].filter(Boolean).join(' · '));
    };

    // the selected slot on the scope: dial, passband, channel highlight
    const sync = () => {
      const { rx } = slotKeys(store);
      const s = store.state[rx], r = store.state.radio;
      if (!s?.config || !r) { pan.setDial(null); pan.setPassband(null); return; }
      const c = s.config;
      const dl = downlinkOfSlot(c.offset_hz, r.rx_lo_hz, store.state.lnbLo);
      const bw = c.sym_rate * (1 + (c.rolloff ?? 0.35));
      pan.setDial(dl);
      pan.setPassband([-bw / 2, bw / 2]);
      if (o.channels) {
        const ch = pan.selectChannel(dl, { sr: c.sym_rate });
        if (ch && Math.abs(ch.hz - dl) > 2e3) pan.selectChannel(null);
      }
      pan.spectrum.el.classList.toggle('is-running', !!s.running);
      status();
    };

    async function tune(downlinkHz, sr) {
      const { n, rx } = slotKeys(store);
      const s = store.state[rx], r = store.state.radio, info = store.state.info;
      if (!s?.available) { showError(new Error(`slot ${n} is not available in this bitstream`), 'Cannot tune'); return; }
      if (!r) return;
      const symRate = sr ?? s.config?.sym_rate;
      const offset = Math.round(offsetFor(downlinkHz, r.rx_lo_hz, store.state.lnbLo));
      const limit = (info?.adc_rate_hz ?? 12e6) / 2;
      if (Math.abs(offset) >= limit) {
        showError(new Error(`${formatMHz(downlinkHz)} MHz is outside the received span (RX LO ${formatMHz(r.rx_lo_hz + store.state.lnbLo)} MHz ± ${limit / 1e6} MHz). An admin can move the RX LO.`), 'Cannot tune');
        return;
      }
      if (sr != null) {
        const chk = checkSymRate(sr, info);
        if (!chk.ok) { showError(new Error(`${formatSymRate(sr)}: ${chk.reason}`), 'Symbol rate not supported'); return; }
      }
      try {
        await station.configureSlot(n, { offset_hz: offset, ...(sr != null ? { sym_rate: symRate } : {}) }, { start: true });
      } catch (err) { showError(err, 'Tuning failed'); }
    }

    pan.on('channel', (e) => { e.preventDefault(); tune(e.detail.hz, e.detail.sr); });
    pan.on('tune', (e) => {
      e.preventDefault();
      if (e.detail.source === 'channel') return;
      tune(e.detail.hz, null);
    });

    const offs = [
      offSpec,
      // (the data range follows the frames: each carries its centre and bin width)
      store.watch(['slot', 'rx0', 'rx1', 'radio', 'lnbLo'], sync),
      store.watch(['spectrumCfg'], rewant),
    ];
    sync();
    return {
      update(n) {
        host.style.setProperty('--ps-split', `${n.split}%`);
        pan.waterfall.setColormap(n.colormap);
        pan.spectrum.setLevels(Math.min(n.minDb, n.maxDb - 10), n.maxDb);
        pan.waterfall.setLevels(Math.min(n.wfMinDb, n.wfMaxDb - 5), n.wfMaxDb);
        pan.setChannels(n.channels ? PLAN : null);
        o.channels = n.channels;
        sync();
      },
      resize: () => true,
      destroy() { offs.forEach((f) => f()); release(); ro.disconnect(); pan.destroy(); },
    };
  },
};
