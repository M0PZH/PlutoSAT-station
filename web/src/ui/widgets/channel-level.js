// A lock-independent reading for pointing a dish at the selected DATV channel.
import { Meter } from 'hamui';
import { selectedChannelBand, measureChannelPeak, ChannelPeakTracker } from '../../measurement/channel-level.js';
import { el } from '../util.js';
import { formatMHz } from '../../freq.js';
import './channel-level.css';

export default {
  type: 'datv-channel-level',
  title: 'Channel level',
  description: 'Smoothed peak-bin dBFS in the selected receive channel, with a resettable best reading for dish alignment. Works before receiver lock.',
  sizes: ['S', 'M', 'L'],
  size: 'M',
  options: [
    { key: 'smoothingMs', type: 'number', label: 'Level smoothing', min: 0, max: 3000, step: 50, unit: 'ms', default: 350 },
  ],
  mount(ctx) {
    const { store } = ctx;
    const root = el('div', { class: 'ps-channel-level' });
    const meterEl = el('div', { class: 'ps-channel-level-meter' });
    const best = el('span', { class: 'ham-mono', text: 'Best —' });
    const tracker = new ChannelPeakTracker({ smoothingMs: ctx.options.smoothingMs });
    const reset = el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm', type: 'button', text: 'Reset peak', onclick: () => { tracker.resetPeak(); paint(); } });
    const bandEl = el('div', { class: 'ps-channel-level-band ham-faint' });
    const note = el('div', { class: 'ps-channel-level-note ham-faint' });
    root.append(meterEl, el('div', { class: 'ps-channel-level-best' }, [best, reset]), bandEl, note);
    ctx.el.append(root);
    const meter = new Meter(meterEl, { type: 'custom', min: -120, max: 0, label: 'Channel peak',
      unit: 'dBFS peak/bin', decimals: 1, segments: 40, peakHold: true, peakHoldMs: 1500 });
    meterEl.setAttribute('aria-valuemin', '-120');
    meterEl.setAttribute('aria-valuemax', '0');
    meter.setOff(true, '—');
    let band, channelKey, frameKey, why = 'Waiting for spectrum', flags = '', lastAt = null;
    let selected = store.state.slot ?? 0;
    let releaseStatus = store.station.want([`rx${selected}.status`]);
    const release = store.station.want(['spectrum']);

    function paint() {
      const reading = tracker.read(performance.now());
      const live = store.state.conn?.state === 'live';
      if (!reading || !live) {
        meter.setOff(true, '—');
        best.textContent = 'Best —'; reset.disabled = true;
        note.textContent = !live ? 'Spectrum connection unavailable' : lastAt != null && performance.now() - lastAt > tracker.staleMs ? 'Spectrum data stale' : why;
      } else {
        meter.setOff(false);
        meter.set(reading.valueDb);
        best.textContent = `Best ${reading.bestDb.toFixed(1)} dBFS`;
        reset.disabled = false;
        const gainHint = store.state.radio?.gain_mode === 'manual' ? 'RX gain affects this reading.' : 'Use manual RX gain for dish alignment.';
        note.textContent = `${flags ? `${flags} · ` : ''}Peak FFT bin, not total channel power. ${gainHint}`;
      }
      ctx.setStatus(`RX ${selected}${flags.includes('sim') ? ' · sim' : ''}`);
    }

    function sync() {
      const state = store.state;
      if (selected !== (state.slot ?? 0)) {
        selected = state.slot ?? 0;
        releaseStatus(); releaseStatus = store.station.want([`rx${selected}.status`]);
      }
      band = selectedChannelBand(state);
      const radio = state.radio;
      const key = JSON.stringify([selected, band.centreHz, band.bandwidthHz, radio?.gain_mode,
        radio?.gain_mode === 'manual' ? radio.gain_db : null, radio?.rf_bandwidth_hz]);
      if (key !== channelKey || state.conn?.state !== 'live') {
        channelKey = key; frameKey = null; tracker.reset(); lastAt = null; flags = '';
        why = band.ok ? 'Waiting for spectrum' : band.reason;
      }
      bandEl.textContent = band.ok
        ? `${formatMHz(band.centreHz + (state.lnbLo ?? 0))} MHz · ${(band.bandwidthHz / 1000).toFixed(1)} kHz channel`
        : band.reason;
      paint();
    }

    const off = store.on('spectrum', frame => {
      if (frame.source !== 0 || !band?.ok) return;
      const result = measureChannelPeak(frame, band);
      if (!result.ok) {
        tracker.reset(); lastAt = null; why = result.reason; paint(); return;
      }
      const key = `${channelKey}:${frame.binHz}:${frame.bins}`;
      if (key !== frameKey) { tracker.reset(); frameKey = key; }
      lastAt = performance.now();
      flags = [frame.simulated ? 'sim' : '', frame.saturated ? 'ADC saturated' : '', frame.overflow ? 'FFT overflow' : ''].filter(Boolean).join(' · ');
      tracker.push(result.peakDb, lastAt, key);
      paint();
    });
    const unwatch = store.watch(['slot', 'rx0', 'rx1', 'status0', 'status1', 'radio', 'lnbLo', 'conn'], sync);
    const timer = setInterval(paint, 250);
    sync();
    return {
      update(options) { tracker.smoothingMs = options.smoothingMs; },
      resize: () => true,
      destroy() { clearInterval(timer); off(); unwatch(); releaseStatus(); release(); meter.destroy(); },
    };
  },
};
