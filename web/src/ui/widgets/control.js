// Settings of the selected receive slot: frequency, symbol rate, MODCOD
// (8PSK on RX core 2.1), pilots, short frames (2.1), roll-off, start / stop. Fields are edited locally and sent with
// Apply (the daemon restarts a running slot with the new configuration).
import { Segmented } from 'hamui';
import { SYM_RATE_PRESETS, checkSymRate, checkSymRateTotal, unavailableReason, symRateLabel, offsetFor, downlinkOfSlot, modcodLabel, hasShort, formatMHz, formatOffset } from '../../freq.js';
import { el, showError } from '../util.js';

const field = (label, control, help) => el('div', { class: 'ham-field' }, [el('label', { text: label }), control, help]);

export default {
  type: 'datv-control',
  title: 'Receiver settings',
  description: 'Frequency, symbol rate, MODCOD, pilots, roll-off; start and stop the receive slot.',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const station = store.station;
    const n = store.state.slot;
    const info = store.state.info || {};
    const form = el('form', { class: 'ps-form', novalidate: true });
    ctx.el.append(form);

    // frequency (downlink MHz)
    const freq = el('input', { class: 'ham-input ham-mono', type: 'text', inputmode: 'decimal', 'aria-label': 'Downlink frequency in MHz' });
    const freqHelp = el('div', { class: 'ham-field-help' });
    // symbol rate: the standard QO-100 values only (integer kS, as transmitters
    // name them); the daemon runs the exact rate of the nearest decimation
    const srSel = el('select', { class: 'ham-select', 'aria-label': 'Symbol rate' });
    for (const sr of SYM_RATE_PRESETS) {
      const chk = checkSymRate(sr, info);
      srSel.append(el('option', { value: String(sr), text: `${symRateLabel(sr)}${chk.ok ? '' : ' (not supported)'}`, disabled: !chk.ok }));
    }
    // a configured rate that is no preset (config file, REST) is shown as it is, but not offered otherwise
    const srOther = el('option', { value: '', hidden: true });
    srSel.append(srOther);
    const srHelp = el('div', { class: 'ham-field-help' });
    // MODCOD
    const mcSel = el('select', { class: 'ham-select', 'aria-label': 'MODCOD' });
    mcSel.append(el('option', { value: 'auto', text: 'Auto (scan)' }));
    for (const m of info.modcods || []) mcSel.append(el('option', { value: m, text: modcodLabel(m) }));
    const pilots = el('input', { type: 'checkbox' });
    const pilotsLbl = el('label', { class: 'ham-switch' }, [pilots, ' Pilots']);
    // short FECFRAMEs (16200 bits): only on a receiver core that has them (info.short_frames, 2.1)
    const short = el('input', { type: 'checkbox' });
    const shortLbl = el('label', { class: 'ham-switch' }, [short, ' Short frames']);
    shortLbl.hidden = !info.short_frames;
    const rollEl = el('div', { class: 'ham-seg ham-seg-sm ham-seg-mono' });
    const roll = new Segmented(rollEl, { items: (info.rolloffs || [0.35, 0.25, 0.2]).map((r) => ({ value: String(r), label: r.toFixed(2) })), label: 'Roll-off' });
    // advanced
    const gold = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0, max: 262142, 'aria-label': 'Gold code' });
    const iters = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 1, max: 63, 'aria-label': 'LDPC iterations' });
    const ddc = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0, max: 8, 'aria-label': 'DDC gain' });
    const adv = el('details', { class: 'ps-adv' }, [el('summary', { text: 'Advanced' }),
      el('div', { class: 'ps-form-row' }, [field('Gold code', gold), field('LDPC iterations', iters), field('DDC gain 2^N', ddc)])]);

    const apply = el('button', { class: 'ham-btn ham-btn-primary', type: 'submit', text: 'Apply' });
    const startBtn = el('button', { class: 'ham-btn', type: 'button', text: 'Start' });
    const msg = el('div', { class: 'ham-field-error', role: 'alert' });

    form.append(
      el('div', { class: 'ps-form-row' }, [field('Downlink MHz', freq, freqHelp), field('Symbol rate', srSel, srHelp)]),
      el('div', { class: 'ps-form-row' }, [field('MODCOD', mcSel), field('Roll-off', rollEl), el('div', { class: 'ham-field ps-pilots' }, [el('label', { text: ' ' }), pilotsLbl, shortLbl])]),
      adv,
      el('div', { class: 'ps-form-actions' }, [startBtn, el('span', { class: 'ham-spacer' }), apply]),
      msg,
    );

    let dirty = false;
    const markDirty = () => { dirty = true; validate(); };
    for (const x of [freq, gold, iters, ddc]) x.addEventListener('input', markDirty);
    for (const x of [srSel, mcSel, pilots, short]) x.addEventListener('change', markDirty);
    roll.on('change', markDirty);

    const symRate = () => +srSel.value;
    const downlink = () => parseFloat(String(freq.value).replace(',', '.')) * 1e6;

    function validate() {
      const r = store.state.radio;
      const sr = symRate();
      let chk = checkSymRate(sr, info);
      // both slots together (RX core 2.0): the other one as it runs
      const others = [0, 1].filter((k) => k !== n).map((k) => store.state[`status${k}`]);
      if (chk.ok) {
        const tot = checkSymRateTotal(chk.nearest, others, info);
        if (!tot.ok) chk = { ...chk, ok: false, reason: tot.reason };
      }
      // the rate the daemon runs: the slot status's exact rate for the configured one
      const st = store.state[`status${n}`], cfg = store.state[`rx${n}`]?.config;
      const running = st?.running && st.sym_rate && cfg && Math.abs((st.sym_rate_config ?? cfg.sym_rate) - sr) < 1;
      const dec = st?.decimation?.text;
      srHelp.textContent = !chk.ok ? chk.reason
        : running ? `${symRateLabel(sr)} (running ${(st.sym_rate / 1e3).toFixed(3)} kS/s${dec ? `, ${dec}` : ''})`
          : `runs at ${(chk.nearest / 1e3).toFixed(3)} kS/s (decimation ${chk.decimation})`;
      srHelp.className = chk.ok ? 'ham-field-help' : 'ham-field-error';
      let ok = chk.ok;
      const dl = downlink();
      if (!Number.isFinite(dl)) { freqHelp.textContent = 'MHz, e.g. 10494.750'; freqHelp.className = 'ham-field-error'; ok = false; }
      else if (r) {
        const off = offsetFor(dl, r.rx_lo_hz, store.state.lnbLo);
        const lim = (info.adc_rate_hz ?? 12e6) / 2;
        const inside = Math.abs(off) < lim;
        freqHelp.textContent = inside ? `IF offset ${formatOffset(off)}` : `outside the received span (±${lim / 1e6} MHz around ${formatMHz(r.rx_lo_hz + store.state.lnbLo)})`;
        freqHelp.className = inside ? 'ham-field-help' : 'ham-field-error';
        ok &&= inside;
      }
      pilots.disabled = mcSel.value === 'auto';
      pilotsLbl.title = pilots.disabled ? 'The MODCOD scan tries both' : '';
      // auto: the scan follows the PLS decoder (frame size included); 9/10 has no short code
      short.disabled = mcSel.value === 'auto' || !hasShort(mcSel.value);
      if (!hasShort(mcSel.value) && mcSel.value !== 'auto') short.checked = false;
      shortLbl.title = mcSel.value === 'auto' ? 'The MODCOD scan reads the frame size from the headers' : short.disabled ? 'No short FECFRAME for 9/10' : '16200-bit FECFRAMEs';
      apply.disabled = !ok || !dirty || !store.state[`rx${n}`]?.available;
      return ok;
    }

    function load() {
      const s = store.state[`rx${n}`], r = store.state.radio;
      const avail = !!s?.available;
      form.classList.toggle('is-unavailable', !avail);
      for (const x of form.querySelectorAll('input, select, button')) x.disabled = !avail;
      if (!avail) { msg.textContent = s ? unavailableReason(n, info) : ''; startBtn.textContent = 'Start'; return; }
      startBtn.textContent = s.running ? 'Stop' : 'Start';
      startBtn.className = `ham-btn ${s.running ? 'ham-btn-danger' : ''}`;
      if (dirty) { validate(); return; }
      const c = s.config || {};
      if (r) freq.value = formatMHz(downlinkOfSlot(c.offset_hz ?? 0, r.rx_lo_hz, store.state.lnbLo), 4);
      const preset = SYM_RATE_PRESETS.find((p) => Math.abs(p - c.sym_rate) < 1);
      srOther.hidden = !!preset || !c.sym_rate;
      if (!preset && c.sym_rate) { srOther.value = String(c.sym_rate); srOther.textContent = `${symRateLabel(c.sym_rate)} (configured)`; }
      srSel.value = preset ? String(preset) : String(c.sym_rate ?? '');
      // a configured MODCOD this core does not offer (config file) is shown as it is
      if (c.modcod && c.modcod !== 'auto' && ![...mcSel.options].some((o) => o.value === c.modcod)) mcSel.append(el('option', { value: c.modcod, text: `${modcodLabel(c.modcod)} (not supported)` }));
      mcSel.value = c.modcod ?? 'auto';
      pilots.checked = !!c.pilots;
      short.checked = !!c.short;
      roll.select(String(c.rolloff ?? 0.35), { silent: true });
      gold.value = c.gold ?? 0; iters.value = c.iterations ?? 30; ddc.value = c.ddc_gain ?? 4;
      msg.textContent = '';
      validate();
    }

    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      if (!validate()) return;
      const r = store.state.radio;
      const patch = {
        offset_hz: Math.round(offsetFor(downlink(), r.rx_lo_hz, store.state.lnbLo)),
        sym_rate: symRate(),
        modcod: mcSel.value,
        pilots: pilots.checked,
        ...(info.short_frames || short.checked ? { short: short.checked && mcSel.value !== 'auto' } : {}),
        rolloff: +roll.value,
        gold: +gold.value, iterations: +iters.value, ddc_gain: +ddc.value,
      };
      apply.disabled = true;
      try {
        await station.configureSlot(n, patch);
        dirty = false;
        msg.textContent = '';
        load();
      } catch (err) {
        msg.textContent = err.message;
        apply.disabled = false;
      }
    });
    startBtn.addEventListener('click', async () => {
      const s = store.state[`rx${n}`];
      startBtn.disabled = true;
      try { await (s?.running ? station.stopSlot(n) : station.startSlot(n)); } catch (err) { showError(err, s?.running ? 'Stop failed' : 'Start failed'); }
      startBtn.disabled = false;
      load();
    });

    const off = store.watch([`rx${n}`, 'radio', 'lnbLo'], load);
    const offSt = store.watch(['status0', 'status1'], () => validate());
    load();
    ctx.setStatus(`slot ${n}`);
    return () => { off(); offSt(); roll.destroy(); };
  },
};
