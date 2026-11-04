// AD9363 settings (admin): RX LO, gain mode and gain, RF bandwidth, and the
// LNB LO the station uses for downlink frequencies (radio.lnb_lo_hz). Only
// offered to admins; the daemon enforces the role anyway (403).
import { formatMHz } from '../../freq.js';
import { el, showError } from '../util.js';

const MODES = [['slow_attack', 'AGC slow'], ['fast_attack', 'AGC fast'], ['hybrid', 'AGC hybrid'], ['manual', 'Manual']];

export default {
  type: 'radio',
  title: 'Radio (admin)',
  description: 'AD9363 receive LO, gain / AGC and RF bandwidth. Admins only.',
  sizes: ['M', 'L'],
  size: 'M',
  mount(ctx) {
    const { store } = ctx;
    const station = store.station;
    const form = el('form', { class: 'ps-form' });
    ctx.el.append(form);
    const lo = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'text', inputmode: 'decimal', 'aria-label': 'RX LO in MHz' });
    const loDl = el('div', { class: 'ham-field-help' });
    const mode = el('select', { class: 'ham-select ham-input-sm', 'aria-label': 'Gain mode' }, MODES.map(([v, t]) => el('option', { value: v, text: t })));
    const gain = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0, max: 73, step: 1, 'aria-label': 'Gain in dB' });
    const bw = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0.2, max: 56, step: 0.1, 'aria-label': 'RF bandwidth in MHz' });
    const lnb = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'text', inputmode: 'decimal', 'aria-label': 'LNB LO in MHz' });
    const rssi = el('span', { class: 'ham-mono', text: '—' });
    const apply = el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary', type: 'submit', text: 'Apply' });
    const f = (label, c, help) => el('div', { class: 'ham-field' }, [el('label', { text: label }), c, help]);
    form.append(
      el('div', { class: 'ps-form-row' }, [f('RX LO (IF) MHz', lo, loDl), f('RF bandwidth MHz', bw)]),
      el('div', { class: 'ps-form-row' }, [f('LNB LO MHz', lnb, el('div', { class: 'ham-field-help', text: 'Downlink = IF + LNB LO, for everyone' }))]),
      el('div', { class: 'ps-form-row' }, [f('Gain mode', mode), f('Gain dB', gain), f('RSSI', rssi)]),
      el('div', { class: 'ps-form-actions' }, [el('span', { class: 'ham-spacer' }), apply]),
    );
    let dirty = false;
    for (const x of [lo, gain, bw, lnb]) x.addEventListener('input', () => { dirty = true; sync(); });
    mode.addEventListener('change', () => { dirty = true; sync(); });

    function sync() {
      gain.disabled = mode.value !== 'manual';
      const v = parseFloat(lo.value) * 1e6;
      loDl.textContent = Number.isFinite(v) ? `downlink ${formatMHz(v + store.state.lnbLo)} MHz (centre)` : '';
      apply.disabled = !dirty;
    }
    function load() {
      const r = store.state.radio;
      if (!r) return;
      rssi.textContent = [r.rssi_db, r.rssi1_db].map((v) => (v != null ? `${v.toFixed(1)}` : '—')).join(' / ') + ' dB';
      rssi.title = 'rx0 (DATV) / rx1 (narrowband)';
      lnb.disabled = r.lnb_lo_hz == null;
      if (dirty) return;
      lo.value = formatMHz(r.rx_lo_hz, 4);
      mode.value = r.gain_mode;
      gain.value = r.gain_db;
      bw.value = +(r.rf_bandwidth_hz / 1e6).toFixed(3);
      lnb.value = r.lnb_lo_hz != null ? String(+(r.lnb_lo_hz / 1e6).toFixed(6)) : '';
      ctx.setStatus(r.managed === false ? 'not managed' : '');
      sync();
    }
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      const patch = { rx_lo_hz: Math.round(parseFloat(lo.value) * 1e6), gain_mode: mode.value, rf_bandwidth_hz: Math.round(parseFloat(bw.value) * 1e6) };
      if (mode.value === 'manual') patch.gain_db = +gain.value;
      const l = parseFloat(String(lnb.value).replace(',', '.'));
      if (!lnb.disabled && Number.isFinite(l) && l > 0) patch.lnb_lo_hz = Math.round(l * 1e6);
      try { await station.setRadio(patch); dirty = false; load(); } catch (err) { showError(err, 'Radio settings rejected'); }
    });
    const release = station.want(['radio']);
    const off = store.watch(['radio', 'lnbLo'], load);
    load();
    return () => { off(); release(); };
  },
};
