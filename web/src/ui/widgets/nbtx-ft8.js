// FT8 / FT4 transmit, WSJT-X style: the six standard messages for the
// contact (Tx1 .. Tx6), the slot (even / odd), the audio offset, Enable TX
// and Halt; the decode list of the receiver (browser or station decoder)
// where a double click answers a station; auto-sequencing through the
// replies addressed to My callsign; and the log of what went out and came
// back. Transmitting needs the transmitter on air in FT8 / FT4 (transmit
// card); the daemon sends in the chosen slots and gates the PA between.
import { el, showError } from '../util.js';
import { mountDecodeList } from './nb-decodes.js';
import { NbTxController } from '../../nbtx/controller.js';
import { isCall } from '../../nbtx/ft8qso.js';

export default {
  type: 'nbtx-ft8',
  title: 'FT8 / FT4 transmit',
  description: 'A WSJT-X-like QSO panel: answer a decode (double click), call CQ, auto-sequence to RR73. Admins only.',
  sizes: ['L', 'XL'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const nt = store.station.nbtx;
    const myGrid = el('input', { class: 'ham-input ham-mono', maxlength: 6, placeholder: 'IO91', autocapitalize: 'characters', 'aria-label': 'My grid' });
    const dxCall = el('input', { class: 'ham-input ham-mono', maxlength: 11, placeholder: 'DX call', autocapitalize: 'characters', 'aria-label': 'DX call' });
    const rpt = el('input', { class: 'ham-input ham-mono', type: 'number', min: -30, max: 30, step: 1, 'aria-label': 'Report sent, dB' });
    const audio = el('input', { class: 'ham-input ham-mono', type: 'number', min: 100, max: 2900, step: 10, 'aria-label': 'TX audio offset, Hz' });
    const parity = el('select', { class: 'ham-select', 'aria-label': 'Transmit slots' }, [el('option', { value: 'even', text: 'Even / 1st' }), el('option', { value: 'odd', text: 'Odd / 2nd' })]);
    const auto = el('input', { type: 'checkbox', checked: !!nt.prefs.autoSeq });
    const enable = el('button', { class: 'ham-btn ham-btn-primary', type: 'button', text: 'Enable TX' });
    const halt = el('button', { class: 'ham-btn ham-btn-danger', type: 'button', text: 'Halt TX' });
    const cq = el('button', { class: 'ham-btn', type: 'button', text: 'CQ' });
    const txList = el('div', { class: 'ps-nbtx-txlist', role: 'radiogroup', 'aria-label': 'Message to send' });
    const radios = {};
    for (const n of [1, 2, 3, 4, 5, 6]) {
      const r = el('input', { type: 'radio', name: `ps-nbtx-tx-${Math.random().toString(36).slice(2)}`, value: String(n) });
      const label = el('span', { class: 'ham-mono' });
      radios[n] = { r, label };
      r.addEventListener('change', () => { if (r.checked) nt.selectTx(n, { parity: parity.value }).catch((err) => showError(err, 'FT8')); });
      txList.append(el('label', { class: 'ps-nbtx-txrow' }, [r, el('span', { class: 'ps-nb-label', text: `Tx${n}` }), label]));
    }
    const state = el('div', { class: 'ps-nbtx-ft8state ham-mono', role: 'status' });
    const log = el('ol', { class: 'ps-nbtx-ft8log ham-mono' });
    const listHost = el('div', { class: 'ps-nbtx-ft8decodes' });
    const hint = el('p', { class: 'ps-tx-hint ham-faint' });
    ctx.el.append(el('div', { class: 'ps-nbtx-ft8' }, [
      el('div', { class: 'ps-form-row' }, [
        el('div', { class: 'ham-field' }, [el('label', { text: 'My grid' }), myGrid]),
        el('div', { class: 'ham-field' }, [el('label', { text: 'DX call' }), dxCall]),
        el('div', { class: 'ham-field' }, [el('label', { text: 'Report (dB)' }), rpt]),
        el('div', { class: 'ham-field' }, [el('label', { text: 'TX audio (Hz)' }), audio]),
        el('div', { class: 'ham-field' }, [el('label', { text: 'Slots' }), parity]),
      ]),
      txList,
      el('div', { class: 'ps-tx-row' }, [enable, halt, cq, el('span', { class: 'ham-spacer' }), el('label', { class: 'ham-check' }, [auto, ' auto sequence'])]),
      state, hint,
      el('div', { class: 'ps-nbtx-ft8cols' }, [listHost, log]),
    ]));

    const dl = mountDecodeList(listHost, store, { compact: true });
    // a click selects (the scopes highlight it); a double click answers it
    let picked = null;
    const offPick = dl.list.on('select', (e) => { picked = e.detail; });
    const onDbl = () => { if (picked) Promise.resolve(nt.pick(picked)).catch((err) => showError(err, 'FT8')); };
    listHost.addEventListener('dblclick', onDbl);

    myGrid.addEventListener('change', () => nt.setPrefs({ myGrid: myGrid.value.trim().toUpperCase() }));
    dxCall.addEventListener('change', () => {
      nt.qso.dxCall = dxCall.value.trim().toUpperCase();
      nt.selectTx(nt.qso.dxCall ? 1 : 6).catch(() => {});
    });
    rpt.addEventListener('change', () => { const v = parseInt(rpt.value, 10); if (Number.isFinite(v)) { nt.qso.report = v; nt.selectTx(nt.qso.tx).catch(() => {}); } });
    audio.addEventListener('change', () => {
      const v = parseFloat(audio.value);
      if (Number.isFinite(v)) nt.configure({ ft8_audio_hz: v }).catch((err) => showError(err, 'Not applied'));
    });
    parity.addEventListener('change', () => nt.selectTx(nt.qso.tx, { parity: parity.value }).catch((err) => showError(err, 'FT8')));
    auto.addEventListener('change', () => nt.setPrefs({ autoSeq: auto.checked }));
    enable.addEventListener('click', () => nt.selectTx(nt.qso.tx, { parity: parity.value, enable: true }).catch((err) => showError(err, 'Enable TX')));
    halt.addEventListener('click', () => nt.ft8({ halt: true }).catch((err) => showError(err, 'Halt')));
    cq.addEventListener('click', () => {
      nt.qso.reset();
      const p = NbTxController.nextParity(Date.now() / 1000, nt.qso.period);
      parity.value = p;
      nt.selectTx(6, { parity: p, enable: true }).catch((err) => showError(err, 'CQ'));
    });

    function render() {
      const s = store.state, c = s.nbtx?.config, st = s.nbtxStatus, f = s.nbtxFt8, q = f.qso || {};
      const msgs = q.messages || nt.qso.messages();
      for (const n of [1, 2, 3, 4, 5, 6]) {
        radios[n].label.textContent = msgs[n] ?? '—';
        radios[n].r.checked = (q.tx ?? nt.qso.tx) === n;
        radios[n].r.disabled = !msgs[n];
      }
      if (document.activeElement !== myGrid) myGrid.value = s.nbtxPrefs.myGrid || '';
      if (document.activeElement !== dxCall) dxCall.value = q.dxCall ?? '';
      if (document.activeElement !== rpt) rpt.value = String(Math.round(q.report ?? nt.qso.report));
      if (c && document.activeElement !== audio) audio.value = String(c.ft8_audio_hz);
      if (document.activeElement !== parity && q.parity) parity.value = q.parity;
      const isFt = ['ft8', 'ft4'].includes(c?.mode);
      const live = s.nbtxMine && ['armed', 'on_air'].includes(s.nbtx?.state);
      enable.disabled = halt.disabled = cq.disabled = !(isFt && live);
      const ft = st?.ft8;
      const tx = ft?.transmitting;
      state.textContent = !isFt ? '' : tx ? `TX ${tx.text}` : ft?.enabled ? `TX enabled: ${ft.text} · next ${ft.next_slot ? new Date(ft.next_slot * 1000).toISOString().slice(11, 19) : '—'} UTC` : 'TX disabled';
      state.dataset.tx = tx ? 'on' : '';
      log.replaceChildren(...f.log.slice(-40).reverse().map((e) => el('li', { 'data-dir': e.dir,
        text: `${new Date((e.slot ?? e.at / 1000) * 1000).toISOString().slice(11, 19)} ${e.dir === 'tx' ? 'TX' : `${String(e.snr ?? '').padStart(3)}`} ${e.text}` })));
      hint.textContent = !s.myCall || !isCall(s.myCall) ? 'Set My callsign in Settings first.'
        : !isFt ? 'Select FT8 or FT4 in the transmit card.'
          : !live ? 'Arm the transmitter and go on air (transmit card): the station then sends in your slots only.'
            : 'Double click a decode to answer it; CQ calls in the next slot.';
      ctx.setStatus(tx ? 'TX' : ft?.enabled ? 'enabled' : '');
    }
    const offs = [store.watch(['nbtx', 'nbtxStatus', 'nbtxMine', 'nbtxFt8', 'nbtxPrefs', 'myCall'], render)];
    render();
    return {
      resize: () => true,
      destroy() { offs.forEach((f) => f()); offPick?.(); listHost.removeEventListener('dblclick', onDbl); dl.destroy(); },
    };
  },
};
