// The transmitter's configuration (PUT /api/tx/0/config, admin): uplink
// carrier, NCO offset, symbol rate (the fixed list), MODCOD (8PSK and short
// frames with TX core 1.2: /api/info tx_core), pilots,
// roll-off, attenuation (with the output estimate, api.md 7.8), callsign,
// the key-frame buffer (auto / manual ms, 7.4); advanced: Gold code, time
// limit, mux delay, the unmodulated test carrier. Edited locally, sent with Apply;
// the plan of the edited values is shown as they change.
import { Segmented } from 'hamui';
import { api } from '../../api/rest.js';
import { symRateLabel, modcodLabel, hasShort, formatMHz, formatOffset, formatSymRate } from '../../freq.js';
import { TX_SYM_RATES, txCodes, ROLLOFFS, ATTEN_MAX_DB, checkTxConfig, downlinkOfUplink, planLine, powerText } from '../../tx/plan.js';
import { el } from '../util.js';

const field = (label, control, help) => el('div', { class: 'ham-field' }, [el('label', { text: label }), control, help]);
const num = (v) => parseFloat(String(v).replace(',', '.'));
// changed on air without a restart (api.md 7.2)
const LIVE = new Set(['freq_hz', 'offset_hz', 'atten_db']);

export default {
  type: 'tx-settings',
  title: 'Transmitter settings',
  description: 'Uplink frequency, offset, symbol rate, MODCOD, pilots, roll-off, attenuation, callsign (admin).',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const tx = store.station.tx;
    const form = el('form', { class: 'ps-form ps-tx-form', novalidate: true });
    ctx.el.append(form);

    const freq = el('input', { class: 'ham-input ham-mono', type: 'text', inputmode: 'decimal', name: 'freq', 'aria-label': 'Uplink carrier frequency in MHz' });
    const freqHelp = el('div', { class: 'ham-field-help' });
    const offset = el('input', { class: 'ham-input ham-mono', type: 'number', step: 50, name: 'offset', 'aria-label': 'NCO offset in kHz' });
    const offHelp = el('div', { class: 'ham-field-help' });
    const srSel = el('select', { class: 'ham-select', name: 'sym_rate', 'aria-label': 'Symbol rate' });
    const srHelp = el('div', { class: 'ham-field-help' });
    const codes = txCodes(store.state.info);
    const mcSel = el('select', { class: 'ham-select', name: 'modcod', 'aria-label': 'MODCOD' }, codes.modcods.map((m) => el('option', { value: m, text: modcodLabel(m) })));
    const pilots = el('input', { type: 'checkbox', name: 'pilots' });
    const short = el('input', { type: 'checkbox', name: 'short' });
    const shortLbl = el('label', { class: 'ham-switch', title: '16200-bit FECFRAMEs (no 9/10)' }, [short, ' Short frames']);
    shortLbl.hidden = !codes.short;
    const rollEl = el('div', { class: 'ham-seg ham-seg-sm ham-seg-mono' });
    const roll = new Segmented(rollEl, { items: ROLLOFFS.map((r) => ({ value: String(r), label: r.toFixed(2) })), label: 'Roll-off' });
    const atten = el('input', { class: 'ham-input ham-mono', type: 'number', min: 0, max: ATTEN_MAX_DB, step: 0.25, name: 'atten', 'aria-label': 'TX attenuation in dB' });
    const attenHelp = el('div', { class: 'ham-field-help', text: 'Output = the board\'s maximum − this. 0 = full power.' });
    const kfEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const kfMode = new Segmented(kfEl, { items: [{ value: 'auto', label: 'Auto' }, { value: 'manual', label: 'Manual' }], label: 'Key-frame buffer mode' });
    const kfMs = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0, max: 5000, step: 10, name: 'keyframe_ms', 'aria-label': 'Key-frame buffer in ms' });
    const kfHelp = el('div', { class: 'ham-field-help' });
    const call = el('input', { class: 'ham-input ham-mono', type: 'text', maxlength: 32, autocapitalize: 'characters', spellcheck: 'false', name: 'callsign', 'aria-label': 'Callsign (service name)' });
    const gold = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 0, max: 262142, 'aria-label': 'Gold code' });
    const timeout = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 10, max: 7200, step: 10, 'aria-label': 'Time limit in seconds' });
    const delay = el('input', { class: 'ham-input ham-input-sm ham-mono', type: 'number', min: 50, max: 5000, step: 10, 'aria-label': 'Mux delay in ms' });
    const carrier = el('input', { type: 'checkbox' });
    const adv = el('details', { class: 'ps-adv' }, [el('summary', { text: 'Advanced' }),
      el('div', { class: 'ps-form-row' }, [field('Gold code', gold), field('Time limit s', timeout), field('Mux delay ms', delay)]),
      el('label', { class: 'ham-switch' }, [carrier, ' Unmodulated test carrier at the uplink frequency (no media; needs an offset)'])]);
    const planEl = el('div', { class: 'ps-tx-planline ham-mono' });
    const msg = el('div', { class: 'ham-field-error', role: 'alert' });
    const apply = el('button', { class: 'ham-btn ham-btn-primary', type: 'submit', text: 'Apply' });
    const revert = el('button', { class: 'ham-btn ham-btn-ghost', type: 'button', text: 'Revert' });
    const liveNote = el('span', { class: 'ham-faint ps-tx-livenote' });

    form.append(
      el('div', { class: 'ps-form-row' }, [field('Uplink MHz', freq, freqHelp), field('Offset kHz', offset, offHelp)]),
      el('div', { class: 'ps-form-row' }, [field('Symbol rate', srSel, srHelp), field('MODCOD', mcSel)]),
      el('div', { class: 'ps-form-row' }, [field('Roll-off', rollEl), el('div', { class: 'ham-field ps-pilots' }, [el('label', { text: ' ' }), el('label', { class: 'ham-switch' }, [pilots, ' Pilots']), shortLbl])]),
      el('div', { class: 'ps-form-row' }, [field('Attenuation dB', atten, attenHelp), field('Callsign', call)]),
      el('div', { class: 'ps-form-row' }, [field('Key-frame buffer', el('div', { class: 'ps-form-row' }, [kfEl, kfMs]), kfHelp)]),
      adv, planEl,
      el('div', { class: 'ps-form-actions' }, [liveNote, el('span', { class: 'ham-spacer' }), revert, apply]),
      msg,
    );

    let dirty = false;
    const markDirty = () => { dirty = true; validate(); schedulePlan(); };
    for (const x of [freq, offset, atten, call, gold, timeout, delay, kfMs]) x.addEventListener('input', markDirty);
    for (const x of [srSel, mcSel, pilots, short, carrier]) x.addEventListener('change', markDirty);
    roll.on('change', markDirty);
    kfMode.on('change', markDirty);

    function draft() {
      return {
        freq_hz: Math.round(num(freq.value) * 1e6), offset_hz: Math.round(num(offset.value) * 1e3), sym_rate: +srSel.value, modcod: mcSel.value,
        pilots: pilots.checked, ...(codes.short || short.checked ? { short: short.checked } : {}), rolloff: +roll.value, atten_db: num(atten.value), callsign: call.value.trim(),
        gold: +gold.value, timeout_s: +timeout.value, mux_delay_ms: +delay.value, carrier_only: carrier.checked,
        keyframe_mode: kfMode.value, keyframe_ms: num(kfMs.value),
      };
    }

    function changedKeys() {
      const c = store.state.tx0?.config || {};
      const d = draft();
      return Object.keys(d).filter((k) => (typeof d[k] === 'number' ? Math.abs(d[k] - (c[k] ?? NaN)) > 1e-6 || !Number.isFinite(c[k]) : d[k] !== c[k]));
    }

    function validate() {
      const slot = store.state.tx0;
      // 9/10 has no short FECFRAME
      short.disabled = !hasShort(mcSel.value);
      if (short.disabled) short.checked = false;
      const d = draft();
      const chk = checkTxConfig(d, slot?.limits);
      const errs = [...chk.errors];
      if (!/^[\x20-\x7e]{1,32}$/.test(d.callsign)) errs.push('callsign: 1..32 printable ASCII characters');
      if (!(d.gold >= 0 && d.gold <= 262142)) errs.push('Gold code 0 .. 262142');
      if (!(d.timeout_s >= 10 && d.timeout_s <= 7200)) errs.push('time limit 10 .. 7200 s');
      if (d.carrier_only && !d.offset_hz) errs.push('the test carrier needs an offset (the tone is the NCO)');
      if (d.keyframe_mode === 'manual' && !(d.keyframe_ms >= 0 && d.keyframe_ms <= 5000)) errs.push('key-frame buffer 0 .. 5000 ms');
      kfMs.disabled = d.keyframe_mode !== 'manual';
      const kf = store.state.txStatus?.keyframe;
      kfHelp.textContent = d.keyframe_mode === 'manual'
        ? 'Air time a key frame may take (added to the mux delay). Too little: frames after key frames leave late.'
        : kf?.measured?.ratio != null
          ? `Measured: key frames ${kf.measured.ratio}× the others → ${Math.round(kf.next?.ms ?? kf.ms)} ms; applies when a transmission starts.`
          : 'Follows the measured key-frame size; applies when a transmission starts.';
      freqHelp.textContent = Number.isFinite(d.freq_hz) ? `downlink ${formatMHz(downlinkOfUplink(d.freq_hz), 4)} · ${formatMHz(chk.low, 4)} .. ${formatMHz(chk.high, 4)}` : 'MHz, e.g. 2405.500';
      freqHelp.className = chk.errors.some((e) => e.startsWith('the signal') || e.startsWith('frequency')) ? 'ham-field-error' : 'ham-field-help';
      offHelp.textContent = `TX LO ${formatMHz(chk.txLo, 4)} MHz (${formatOffset(d.offset_hz)})`;
      offHelp.className = chk.errors.some((e) => e.startsWith('offset')) ? 'ham-field-error' : 'ham-field-help';
      const st = store.state.txStatus, plan = store.state.tx0?.plan;
      const running = plan && Math.abs((plan.sym_rate_config ?? d.sym_rate) - d.sym_rate) < 1 ? plan : null;
      srHelp.textContent = running ? `runs at ${formatSymRate(running.sym_rate)} (${st?.sps?.text ?? `${running.sps} samples / symbol`})` : 'the exact rate follows from 12 MS/s / samples per symbol';
      attenHelp.className = d.atten_db < 10 ? 'ham-field-error' : 'ham-field-help';
      const pw = slot?.power ? `Output ${powerText(slot.power, d.atten_db)}.` : 'Output = the board\'s maximum − this. 0 = full power.';
      attenHelp.textContent = d.atten_db < 10 ? `Near full power: check the PA and the dish before going on air. ${slot?.power ? pw : ''}` : pw;
      msg.textContent = errs.join(' · ');
      const changed = changedKeys();
      const state = slot?.state ?? 'off';
      liveNote.textContent = dirty && state !== 'off' && changed.length
        ? (changed.every((k) => LIVE.has(k)) ? 'Changes apply live.' : 'Applying restarts the transmitter (a short break).') : '';
      const admin = store.state.role === 'admin';
      apply.disabled = !admin || !dirty || !!errs.length || !slot?.available;
      revert.disabled = !dirty;
      return !errs.length;
    }

    // the plan of the edited values (GET /api/tx/plan with the query), as they change
    let planTimer = 0, planSeq = 0;
    function schedulePlan() {
      clearTimeout(planTimer);
      planTimer = setTimeout(async () => {
        const d = draft(), n = ++planSeq;
        const ac = tx.prefs.acodec === 'aac' ? 'aac' : 'opus';
        try {
          const p = await api.txPlan({ sym_rate: d.sym_rate, modcod: d.modcod, pilots: d.pilots, ...(d.short ? { short: true } : {}), rolloff: d.rolloff, audio_codec: ac });
          if (n !== planSeq) return;
          const r = p.recommended || {};
          planEl.textContent = `Plan: ${planLine(p)} · ${r.width}x${r.height} ${r.fps} fps, key frame every ${r.keyint_s} s · delay ${p.mux?.delay_ms?.toFixed(0)} ms`;
          planEl.title = 'GET /api/tx/plan for these values; the Plan card has the details';
        } catch (e) { if (n === planSeq) planEl.textContent = `Plan: ${e.message}`; }
      }, 150);
    }

    function load() {
      const slot = store.state.tx0;
      const avail = !!slot?.available;
      form.classList.toggle('is-unavailable', !avail);
      if (!slot) return;
      const rates = slot.limits?.sym_rates?.length ? slot.limits.sym_rates : TX_SYM_RATES;
      if (srSel.options.length !== rates.length) srSel.replaceChildren(...rates.map((r) => el('option', { value: String(r), text: symRateLabel(r) })));
      atten.max = slot.limits?.atten_max_db ?? ATTEN_MAX_DB;
      if (dirty) { validate(); return; }
      const c = slot.config || {};
      freq.value = formatMHz(c.freq_hz, 4);
      offset.value = String(+((c.offset_hz ?? 0) / 1e3).toFixed(3));
      const preset = rates.find((r) => Math.abs(r - c.sym_rate) < 1);
      if (!preset && c.sym_rate) srSel.append(el('option', { value: String(c.sym_rate), text: `${symRateLabel(c.sym_rate)} (configured)` }));
      srSel.value = String(preset ?? c.sym_rate);
      if (c.modcod && ![...mcSel.options].some((o) => o.value === c.modcod)) mcSel.append(el('option', { value: c.modcod, text: modcodLabel(c.modcod) }));
      mcSel.value = c.modcod ?? 'qpsk2/3';
      pilots.checked = !!c.pilots;
      short.checked = !!c.short;
      roll.select(String(c.rolloff ?? 0.35), { silent: true });
      atten.value = String(c.atten_db ?? 30);
      call.value = c.callsign ?? '';
      gold.value = c.gold ?? 0; timeout.value = c.timeout_s ?? 900; delay.value = c.mux_delay_ms ?? 200;
      carrier.checked = !!c.carrier_only;
      kfMode.select(c.keyframe_mode === 'manual' ? 'manual' : 'auto', { silent: true });
      kfMs.value = String(c.keyframe_ms ?? 500);
      msg.textContent = '';
      validate();
      schedulePlan();
    }

    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      if (!validate()) return;
      const d = draft();
      const keys = changedKeys();
      const patch = Object.fromEntries(keys.map((k) => [k, d[k]]));
      // the plan follows the browser's sound codec (Opus or AAC overhead)
      if (tx.prefs.acodec === 'opus' || tx.prefs.acodec === 'aac') patch.audio_codec = tx.prefs.acodec;
      if (['h264', 'h265', 'av1'].includes(tx.prefs.vcodec)) patch.video_codec = tx.prefs.vcodec;
      apply.disabled = true;
      try {
        await tx.configure(patch);
        dirty = false;
        load();
      } catch (err) {
        msg.textContent = err.message;
        apply.disabled = false;
      }
    });
    revert.addEventListener('click', () => { dirty = false; load(); });

    const off = store.watch(['tx0', 'role'], load);
    const offSt = store.watch(['txStatus'], () => { if (dirty) validate(); });
    load();
    return () => { off(); offSt(); roll.destroy(); kfMode.destroy(); clearTimeout(planTimer); };
  },
};
