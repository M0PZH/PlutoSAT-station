// CW from the keyboard: a text box whose lines go into the daemon's
// type-ahead keyer (nbtx.cw), the speed, macros, what is still queued and
// what was sent. Keying needs the transmitter on air in CW (PTT in the
// transmit card); the daemon gates the PA between the words.
import { el, showError } from '../util.js';

const MACROS = [
  ['CQ', (c) => `CQ CQ CQ DE ${c} ${c} K`],
  ['QRZ?', () => 'QRZ?'],
  ['599', (c) => `TU 599 599 DE ${c} K`],
  ['73', (c) => `TU 73 DE ${c} <SK>`],
];

export default {
  type: 'nbtx-cw',
  title: 'CW keyer',
  description: 'Type CW: the text is sent by the station\'s keyer at the set speed (type-ahead). Admins only.',
  sizes: ['M', 'L'],
  size: 'M',
  mount(ctx) {
    const { store } = ctx;
    const nt = store.station.nbtx;
    const input = el('textarea', { class: 'ham-input ham-mono ps-nbtx-cwtext', rows: 2, placeholder: 'Type and press Enter to send (Shift+Enter: new line)', autocapitalize: 'characters', spellcheck: 'false', 'aria-label': 'CW text' });
    const send = el('button', { class: 'ham-btn ham-btn-primary', type: 'button', text: 'Send' });
    const stop = el('button', { class: 'ham-btn ham-btn-danger', type: 'button', text: 'Stop', title: 'Drop the queue and stop at once' });
    const wpm = el('input', { class: 'ham-input ham-mono', type: 'number', min: 5, max: 60, step: 1, 'aria-label': 'Speed, WPM' });
    const macros = el('div', { class: 'ps-tx-row' }, MACROS.map(([label, f]) => el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: label,
      onclick: () => queue(f((store.state.myCall || 'N0CALL').toUpperCase())) })));
    const sentEl = el('div', { class: 'ham-mono ps-nbtx-cwsent' }, [el('span', { class: 'ps-nbtx-cw-sent' }), el('span', { class: 'ps-nbtx-cw-cur' }), el('span', { class: 'ps-nbtx-cw-pend' })]);
    const hint = el('p', { class: 'ps-tx-hint ham-faint' });
    ctx.el.append(el('div', { class: 'ps-nbtx-cw' }, [
      sentEl, input,
      el('div', { class: 'ps-tx-row' }, [send, stop, el('span', { class: 'ham-spacer' }), el('label', { class: 'ps-nb-label', text: 'WPM' }), wpm]),
      macros, hint,
    ]));

    async function queue(text) {
      if (!text.trim()) return;
      try {
        const r = await nt.cw(`${text.trim()} `);
        if (r.dropped) showError(new Error(`${r.dropped} character(s) cannot be sent in Morse and were left out`), 'CW');
      } catch (err) { showError(err, 'CW not queued'); }
    }
    const sendBox = () => { const t = input.value; input.value = ''; queue(t); };
    send.addEventListener('click', sendBox);
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); sendBox(); } });
    stop.addEventListener('click', () => nt.cw(null, { clear: true }).catch((err) => showError(err, 'Stop failed')));
    wpm.addEventListener('change', () => {
      const v = parseFloat(wpm.value);
      if (Number.isFinite(v)) nt.configure({ cw_wpm: v }).catch((err) => showError(err, 'Not applied'));
    });

    function render() {
      const s = store.state, c = s.nbtx?.config, st = s.nbtxStatus, cw = st?.cw;
      if (c && document.activeElement !== wpm) wpm.value = String(c.cw_wpm);
      const isCw = c?.mode === 'cw';
      const mine = s.nbtxMine && ['armed', 'on_air'].includes(s.nbtx?.state);
      for (const b of [send, stop, ...macros.children]) b.disabled = !mine || !isCw;
      sentEl.children[0].textContent = cw?.sent ?? '';
      sentEl.children[1].textContent = cw?.current ?? '';
      sentEl.children[2].textContent = cw?.pending ?? '';
      sentEl.dataset.keyed = cw?.keyed ? 'on' : '';
      hint.textContent = !isCw ? 'Select CW in the transmit card.'
        : !mine ? 'Arm the transmitter (transmit card) to type ahead; the keyer sends while it is on air.'
          : s.nbtx.state !== 'on_air' ? 'Armed: text waits in the queue until you go on air (PTT).'
            : cw?.pending ? `${cw.pending_s.toFixed(1)} s queued at ${cw.wpm} WPM` : 'On air: type to send.';
      ctx.setStatus(cw?.keyed ? 'keying' : '');
    }
    const off = store.watch(['nbtx', 'nbtxStatus', 'nbtxMine'], render);
    render();
    return () => off();
  },
};
