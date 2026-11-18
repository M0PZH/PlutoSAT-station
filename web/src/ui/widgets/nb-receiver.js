// This browser's narrowband receiver: the VFO (downlink frequency digits and
// a tuning knob), mode, filter and AGC presets, the S-meter (from the 10 Hz
// meter messages), sound (on / volume / mute), FT8 / FT4 decoding (off /
// FT8 / FT4; the newest decode under the S-meter, and on phones the whole
// list there, opened by a tap), RADE digital voice (off / on, its sync
// state) and the session's figures.
// When all receivers are taken it says who holds them and offers to watch
// the overview only.
import { FrequencyDisplay, Knob, Meter, Segmented, bandplans, regionAt } from 'hamui';
import { sMeter, DEFAULT_S_CAL_DB, modeLabel, fineStep, MODES, DEFAULT_FILTERS, AGC_PRESETS } from '../../nb/tuning.js';
import { formatMHz } from '../../freq.js';
import { el, kvGrid, showError } from '../util.js';
import { channelRows } from './nb-common.js';
import { mountDecodeList, ft8Status } from './nb-decodes.js';
import { radeStatusText } from '../../nb/rade.js';

const AGC_LABEL = { fast: 'Fast', medium: 'Med', slow: 'Slow', off: 'Off' };
const filterLabel = (mode, hz) => (mode === 'cw' ? `${hz} Hz` : `${(hz / 1000).toFixed(1)} k`);

export default {
  type: 'nb-receiver',
  title: 'Receiver',
  description: 'Your narrowband receiver: frequency, mode, filter, AGC, S-meter and sound.',
  sizes: ['M', 'L'],
  size: 'L',
  options: [
    { key: 'audioTarget', type: 'range', label: 'Audio buffer', min: 40, max: 300, step: 10, unit: 'ms', default: 80,
      help: 'The minimum; the buffer grows by itself when the network jitters.' },
    { key: 'details', type: 'toggle', label: 'Show details', default: true, sizes: ['L'] },
  ],
  mount(ctx) {
    const { store, options: o, size, setStatus } = ctx;
    const station = store.station, nb = station.nb;
    const root = el('div', { class: 'ps-nb-rx' });
    ctx.el.append(root);

    // ---------------------------------------------------------- controls
    const badge = el('span', { class: 'ham-badge', text: '—' });
    const freqEl = el('div', { class: 'ps-nb-freq' });
    const lnb0 = store.state.lnbLo;
    const cfg0 = store.state.nbConfig;
    const freq = new FrequencyDisplay(freqEl, {
      value: (store.state.nbWant.freq_hz || 739.75e6) + lnb0, digits: 11, subDigits: 3, minPlace: 0,
      min: (cfg0?.vfo_min_hz ?? 739.45e6) + lnb0, max: (cfg0?.vfo_max_hz ?? 740.05e6) + lnb0,
      size: size === 'L' ? 'lg' : 'md', label: 'Receive frequency (downlink)',
    });
    const meterEl = el('div', { class: 'ps-nb-smeter' });
    const meter = new Meter(meterEl, { type: 's', label: 'S', segments: 30, peakHold: true });
    meter.setOff(true, '—');

    const modeEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const mode = new Segmented(modeEl, { label: 'Mode', items: MODES.map((m) => ({ value: m, label: modeLabel(m) })), value: store.state.nbWant.mode });
    const filterEl = el('div', { class: 'ham-seg ham-seg-sm ham-seg-mono' });
    const filter = new Segmented(filterEl, { label: 'Filter', items: [], value: '' });
    const agcEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const agc = new Segmented(agcEl, { label: 'AGC', items: AGC_PRESETS.map((a) => ({ value: a, label: AGC_LABEL[a] })), value: store.state.nbWant.agc });

    // tuning knob: HamUI's endless knob, one detent = the fine step of the mode
    const tuneEl = el('div');
    const tune = new Knob(tuneEl, { endless: true, step: fineStep(store.state.nbWant.mode), unit: 'Hz', label: 'Tune', size: 'sm', haptics: true });
    const volEl = el('div');
    const vol = new Knob(volEl, { min: 0, max: 100, step: 1, value: Math.round(store.state.nbVolume * 100), label: 'Volume', unit: '%', size: 'sm', defaultValue: 80 });
    const muteBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', 'aria-label': 'Mute' });
    const soundBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary ps-nb-sound', type: 'button', text: 'Turn sound on' });
    const decEl = el('div', { class: 'ham-seg ham-seg-sm ps-ft8-mode' });
    const dec = new Segmented(decEl, { label: 'Decode FT8 / FT4', items: [{ value: 'off', label: 'Off' }, { value: 'FT8', label: 'FT8' }, { value: 'FT4', label: 'FT4' }], value: store.state.ft8Mode });

    // RADE digital voice: decoded in this browser, its speech replaces the receiver's sound
    const voiceEl = el('div', { class: 'ham-seg ham-seg-sm ps-rade-mode' });
    const voice = new Segmented(voiceEl, { label: 'Digital voice', items: [{ value: 'off', label: 'Off' }, { value: 'rade', label: 'RADE' }], value: store.state.radeOn ? 'rade' : 'off' });
    const voiceText = el('span', { class: 'ps-rade-text ham-mono' });

    // FT8 / FT4: the newest decode under the S-meter; a tap opens the list
    // there (on phones; with a decodes card on the page it scrolls to it)
    const stripText = el('span', { class: 'ps-ft8-text' });
    const stripState = el('span', { class: 'ps-ft8-state ham-mono' });
    const strip = el('button', { class: 'ps-ft8-strip', type: 'button', hidden: true, 'aria-expanded': 'false' }, [
      el('span', { class: 'ps-ft8-chev', 'aria-hidden': 'true', text: '▸' }), stripState, stripText]);
    const inline = el('div', { class: 'ps-ft8-inline', hidden: true });
    let inlineList = null;

    const details = kvGrid([
      ['channel', 'Channel'], ['offset', 'Channel offset'], ['buffer', 'Audio buffer'], ['jitter', 'Arrival jitter'],
      ['level', 'Signal'], ['agc', 'AGC gain'], ['under', 'Underruns / drops'], ['gaps', 'Gaps'], ['delay', 'Demod delay'],
    ], 'ps-kv-2 ps-kv-small');

    const controls = el('div', { class: 'ps-nb-controls' }, [
      el('div', { class: 'ps-nb-head' }, [badge, freqEl]),
      meterEl,
      strip, inline,
      el('div', { class: 'ps-nb-row' }, [modeEl, filterEl, agcEl]),
      el('div', { class: 'ps-nb-row ps-nb-audio' }, [tuneEl, volEl, muteBtn, soundBtn]),
      el('div', { class: 'ps-nb-row' }, [el('span', { class: 'ps-nb-label', text: 'Decode' }), decEl]),
      el('div', { class: 'ps-nb-row' }, [el('span', { class: 'ps-nb-label', text: 'Voice' }), voiceEl, voiceText]),
    ]);
    if (size === 'L' && o.details) controls.append(details.root);

    // the "no free channel" / closed / overview-only panel
    const noteTitle = el('b');
    const noteText = el('p', { class: 'ham-muted' });
    const holders = el('ul', { class: 'ps-nb-holders' });
    const watchBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Watch the overview only' });
    const retryBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary', type: 'button', text: 'Try again' });
    const note = el('div', { class: 'ps-nb-note', hidden: true, role: 'status' }, [noteTitle, noteText, holders,
      el('div', { class: 'ps-form-actions' }, [watchBtn, el('span', { class: 'ham-spacer' }), retryBtn])]);
    root.append(note, controls);

    // ---------------------------------------------------------- input
    const offs = [];
    offs.push(freq.on('change', (e) => { if (e.detail.source !== 'api') nb.set({ freq_hz: e.detail.hz - store.state.lnbLo }); }));
    offs.push(mode.on('change', (e) => nb.set({ mode: e.detail.value })));
    offs.push(filter.on('change', (e) => nb.set({ filter_hz: +e.detail.value })));
    offs.push(agc.on('change', (e) => nb.set({ agc: e.detail.value })));
    offs.push(tune.on('change', (e) => {
      if (e.detail.steps) nb.set({ freq_hz: store.state.nbWant.freq_hz + e.detail.steps * fineStep(store.state.nbWant.mode) });
    }));
    offs.push(vol.on('change', (e) => {
      nb.setVolume(e.detail.value / 100, false);
      if (!nb.audio.running) startSound();
      render();
    }));
    muteBtn.addEventListener('click', () => {
      if (!nb.audio.running) { nb.setVolume(store.state.nbVolume, false); startSound(); return; }
      nb.setVolume(store.state.nbVolume, !store.state.nbMuted);
      render();
    });
    soundBtn.addEventListener('click', () => startSound());
    offs.push(dec.on('change', (e) => {
      const m = e.detail.value;
      // the decoder wants USB (its search range is 100 - 3100 Hz of audio)
      if (m !== 'off' && store.state.nbWant.mode !== 'usb') nb.set({ mode: 'usb' });
      nb.ft8.setMode(m);
    }));
    offs.push(voice.on('change', (e) => {
      const on = e.detail.value === 'rade';
      // RADE runs in a USB channel (its carriers fill 750 - 2250 Hz of audio)
      if (on && store.state.nbWant.mode !== 'usb') nb.set({ mode: 'usb' });
      nb.rade.setOn(on);
    }));
    const renderRade = () => {
      const s = store.state;
      voice.select(s.radeOn ? 'rade' : 'off', { silent: true });
      voiceText.textContent = s.radeOn ? radeStatusText(s) : '';
      voiceText.classList.toggle('is-sync', !!(s.radeOn && s.radeStatus?.sync));
      voiceText.classList.toggle('is-error', s.radeState === 'error');
    };
    offs.push(store.watch(['radeOn', 'radeState', 'radeStatus', 'radeError'], renderRade));
    renderRade();
    const setInline = (open) => {
      if (open && !inlineList) inlineList = mountDecodeList(inline, store, { compact: true });
      inline.hidden = !open;
      controls.classList.toggle('is-decodes', open);
      strip.setAttribute('aria-expanded', String(open));
      strip.querySelector('.ps-ft8-chev').textContent = open ? '▾' : '▸';
      if (open) inlineList.list.scrollToEnd();
    };
    strip.addEventListener('click', () => {
      const card = document.querySelector('.hd-card[data-type="nb-decodes"]');
      if (card && inline.hidden) { card.scrollIntoView({ behavior: 'smooth', block: 'nearest' }); return; }
      setInline(inline.hidden);
    });
    const renderFt8 = () => {
      const s = store.state;
      dec.select(s.ft8Mode, { silent: true });
      strip.hidden = s.ft8Mode === 'off';
      if (strip.hidden && !inline.hidden) setInline(false);
      const last = nb.ft8.history.at(-1);
      stripState.textContent = s.ft8State === 'running' ? `${s.ft8Mode} ${s.ft8Stats?.decodes ?? 0}` : s.ft8Mode;
      stripText.textContent = s.ft8State !== 'running' ? ft8Status(s).replace(/^FT[48] · /, '')
        : last ? `${utc(last.time)} ${last.snr > 0 ? '+' : ''}${last.snr} ${last.message}` : 'listening… (decodes at the end of each slot)';
      strip.classList.toggle('is-error', s.ft8State === 'error');
    };
    const utc = (ms) => new Date(ms).toISOString().slice(11, 19);
    offs.push(store.watch(['ft8Mode', 'ft8State', 'ft8Stats'], renderFt8));
    offs.push(store.on('ft8.decodes', renderFt8));
    renderFt8();
    watchBtn.addEventListener('click', () => nb.watchOnly());
    retryBtn.addEventListener('click', () => nb.retry());

    async function startSound() {
      try { await nb.startAudio(); } catch (err) { showError(err, 'No sound'); }
      render();
    }

    // ---------------------------------------------------------- meter
    let lastMeter = null;
    offs.push(store.on('nb.meter', (f) => {
      const s = store.state.nbSession;
      if (!s || f.session !== s.id) return;
      lastMeter = f;
      const r = sMeter(f.levelDb, store.state.sCalDb ?? DEFAULT_S_CAL_DB);
      if (meter.options.off) meter.setOff(false);
      meter.set(r.dbm, r.label);
      meterEl.dataset.s = r.label;
      meterEl.title = `${f.levelDb.toFixed(1)} dBFS in the passband (peak ${f.peakDb.toFixed(1)}, channel ${f.channelDb.toFixed(1)}) = ${r.dbm.toFixed(1)} dBm with the calibration`;
    }));
    offs.push(store.on('nb.reset', () => { lastMeter = null; meter.setOff(true, '—'); }));

    // ---------------------------------------------------------- state
    let filterMode = null;
    function render() {
      const s = store.state, w = s.nbWant, lnb = s.lnbLo, c = s.nbConfig;
      const sess = s.nbSession;
      if (c) { freq.options.min = c.vfo_min_hz + lnb; freq.options.max = c.vfo_max_hz + lnb; }
      if (w.freq_hz) freq.set(w.freq_hz + lnb, { silent: true });
      mode.select(w.mode, { silent: true });
      if (filterMode !== w.mode || !filter.buttons?.length) {
        filterMode = w.mode;
        const list = c?.filters?.[w.mode] ?? DEFAULT_FILTERS[w.mode];
        filter.setItems(list.map((hz) => ({ value: String(hz), label: filterLabel(w.mode, hz) })), String(w.filter_hz));
      }
      filter.select(String(w.filter_hz), { silent: true });
      if (tune.options.step !== fineStep(w.mode)) { tune.options.step = fineStep(w.mode); tune.render(); }
      agc.select(w.agc, { silent: true });

      // badge and the notice panel
      const state = s.nbState;
      const [text, tone] = {
        open: [sess ? `RX ${sess.channel}` : 'Receiving', 'rx'], opening: ['Opening…', 'warn'], full: ['No free receiver', 'tx'],
        watch: ['Overview only', ''], busy: ['Core busy', 'tx'], unavailable: ['Unavailable', 'tx'], closed: ['Closed', 'warn'],
        error: ['Error', 'tx'], off: ['Off', ''],
      }[state] || [state, ''];
      badge.textContent = text;
      badge.className = `ham-badge${tone ? ` ham-badge-${tone}` : ''}`;
      const showNote = ['full', 'watch', 'busy', 'unavailable', 'closed', 'error'].includes(state);
      note.hidden = !showNote;
      controls.classList.toggle('is-off', !sess);
      if (showNote) {
        const rows = channelRows(s);
        const n = s.nbTable?.channels ?? rows.length ?? 4;
        noteTitle.textContent = {
          full: `All ${n} receivers are in use`, watch: 'Watching the overview only', busy: 'The narrowband core is busy',
          unavailable: 'Narrowband receive is not available', closed: 'The receiver was closed', error: 'The receiver could not be opened',
        }[state];
        noteText.textContent = {
          full: 'Every narrowband receiver of the station is taken. You can watch the overview (the waterfall above) meanwhile; try again when one is free.',
          watch: 'You have no receiver of your own: the overview and the others\' markers stay live.',
          busy: s.nbError?.message || 'Another program on the board uses the narrowband core (plutosat nbiq).',
          unavailable: s.nbError?.message || 'This bitstream has no narrowband core.',
          closed: s.nbError?.message || '',
          error: s.nbError?.message || '',
        }[state];
        holders.replaceChildren(...(state === 'full' || state === 'watch' ? rows : []).map((r) => el('li', {}, [
          el('span', { class: 'ham-mono', text: `RX ${r.channel}` }),
          el('span', { text: r.who }),
          el('span', { class: 'ham-mono ham-muted', text: r.session ? `${formatMHz(r.session.downlink_hz ?? r.session.freq_hz + lnb, 4)} ${modeLabel(r.session.mode)}` : r.state }),
        ])));
        watchBtn.hidden = state === 'watch' || state === 'unavailable';
        retryBtn.textContent = state === 'watch' ? 'Get a receiver' : 'Try again';
      }

      // sound
      const running = nb.audio.running;
      soundBtn.hidden = running;
      muteBtn.textContent = !running ? 'Sound off' : s.nbMuted ? 'Unmute' : 'Mute';
      muteBtn.setAttribute('aria-label', s.nbMuted || !running ? 'Unmute' : 'Mute');
      muteBtn.classList.toggle('is-active', running && s.nbMuted);
      if (Math.round(s.nbVolume * 100) !== vol.get()) vol.set(Math.round(s.nbVolume * 100), { silent: true });

      const a = nb.audio.stats();
      const ms = (v) => (v == null ? '—' : `${(v * 1000).toFixed(0)} ms`);
      details.set('channel', sess ? `${sess.channel} · session ${sess.id}` : '—');
      details.set('offset', sess ? `${((sess.tune_hz ?? 0) / 1e3).toFixed(2)} kHz${sess.recentres ? ` · moved ${sess.recentres}×` : ''}` : '—');
      details.set('buffer', a.fill == null ? (running ? 'filling' : 'sound off') : `${ms(a.fill)} / ${ms(a.target)}`);
      details.set('jitter', `${ms(a.jitter)} (min. ${ms(a.minTarget)})`);
      details.set('under', `${a.underruns} / ${a.drops}`, a.underruns + a.drops > 0 ? 'warn' : '');
      details.set('gaps', `${a.gaps} · lost msgs ${a.seqGaps}`, a.seqGaps ? 'warn' : '');
      details.set('delay', sess?.audio_delay_ms != null ? `${sess.audio_delay_ms.toFixed(1)} ms` : '—');
      details.set('agc', lastMeter ? `${lastMeter.agcDb.toFixed(1)} dB` : '—');
      details.set('level', lastMeter ? `${lastMeter.levelDb.toFixed(1)} dBFS · ${sMeter(lastMeter.levelDb, s.sCalDb ?? DEFAULT_S_CAL_DB).dbm.toFixed(0)} dBm` : '—');
      // the band plan segment the dial is in (AMSAT-DL plan)
      const seg = w.freq_hz ? regionAt(bandplans.qo100Narrowband, w.freq_hz + lnb) : null;
      setStatus(sess ? [`${modeLabel(w.mode)} · ${filterLabel(w.mode, w.filter_hz)} · AGC ${w.agc}`, seg && `${seg.label} segment`].filter(Boolean).join(' · ') : '');
    }

    offs.push(store.watch(['nbWant', 'nbSession', 'nbState', 'nbError', 'nbTable', 'nbConfig', 'lnbLo', 'nbMuted', 'nbVolume'], render));
    offs.push(store.on('nb.audio-state', render));
    const timer = setInterval(render, 1000);
    nb.setAudioTarget(o.audioTarget / 1000);
    render();
    return {
      update(n) { nb.setAudioTarget(n.audioTarget / 1000); },
      destroy() {
        clearInterval(timer);
        offs.forEach((f) => f());
        inlineList?.destroy();
        for (const c of [freq, meter, mode, filter, agc, tune, vol, dec, voice]) c.destroy?.();
      },
    };
  },
};
