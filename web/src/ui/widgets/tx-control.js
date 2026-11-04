// The transmitter's control card: the state (a large OFF / ARMED / ON AIR),
// Arm with the daemon's confirmation summary, PTT (toggle or hold), Off,
// the countdowns (time limit, arm timeout, heartbeat age) and the stops
// of the watchdogs. Admins only (the view is not offered to users).
import { Modal, Segmented, Ptt } from 'hamui';
import { armSummaryRows, armSecondsLeft } from '../../tx/plan.js';
import { formatMHz, formatSymRate, modcodLabel } from '../../freq.js';
import { el, showError } from '../util.js';

const STATE_TEXT = { off: 'OFF', armed: 'ARMED', on_air: 'ON AIR' };

/**
 * The confirmation dialog. Resolves true (go on / keep armed) or false
 * (cancel: the caller switches off). `secondsLeft()`: the arm timeout's
 * countdown (default: the local estimate of `arm`).
 */
export function confirmDialog(arm, { holdMode = false, secondsLeft = () => armSecondsLeft(null, arm) } = {}) {
  return new Promise((resolve) => {
    const dlg = el('dialog', { class: 'ham-modal ps-tx-confirm', 'aria-labelledby': 'ps-tx-confirm-title' });
    const rows = armSummaryRows(arm.summary, arm.limits);
    const check = el('input', { type: 'checkbox', class: 'ps-tx-confirm-check' });
    const go = el('button', { class: 'ham-btn ham-btn-danger ps-tx-go', type: 'button', disabled: true, text: holdMode ? 'Confirm (then hold PTT)' : 'Go on air' });
    const cancel = el('button', { class: 'ham-btn', type: 'button', text: 'Cancel (off)' });
    const left = el('span', { class: 'ham-faint ps-tx-expiry' });
    const outside = rows.some(([, , tone]) => tone === 'tx');
    dlg.append(
      el('div', { class: 'ham-modal-head' }, [el('h3', { class: 'ham-modal-title', id: 'ps-tx-confirm-title', text: 'Confirm the transmission' })]),
      el('div', { class: 'ham-modal-body ham-stack' }, [
        el('p', { class: 'ps-tx-confirm-note', text: 'The transmitter is armed (attenuation at its idle maximum, no signal). Check what the station will send:' }),
        el('dl', { class: 'ps-kv' }, rows.flatMap(([k, v, tone]) => [el('dt', { text: k }), el('dd', { text: v, 'data-tone': tone || '' })])),
        el('label', { class: 'ham-check ps-tx-confirm-label' }, [check, ' I have checked frequency, power and band, and I am licensed to transmit here.']),
        outside ? el('p', { class: 'ham-field-error', text: 'The signal is outside the configured band.' }) : null,
      ]),
      el('div', { class: 'ham-modal-foot' }, [left, el('span', { class: 'ham-spacer' }), cancel, go]),
    );
    document.body.append(dlg);
    const m = new Modal(dlg, { dismissible: false });
    let result = false;
    check.addEventListener('change', () => { go.disabled = !check.checked || outside; });
    go.addEventListener('click', () => { result = true; m.close(); });
    cancel.addEventListener('click', () => { result = false; m.close(); });
    const tick = () => {
      const left_s = secondsLeft();
      const s = left_s == null ? null : Math.ceil(left_s);
      left.textContent = s == null ? 'armed' : `armed: off in ${s} s without going on air`;
      if (s != null && s <= 0) { result = false; m.close(); }
    };
    tick();
    const timer = setInterval(tick, 500);
    m.on('close', () => { clearInterval(timer); m.destroy(); dlg.remove(); resolve(result); });
    m.open();
    // Escape closes as cancel (the dialog's cancel event, dismissible: false blocks only the backdrop)
    dlg.addEventListener('cancel', (e) => { e.preventDefault(); result = false; m.close(); });
  });
}

export default {
  type: 'tx-control',
  title: 'Transmit',
  description: 'DATV transmitter: arm, confirm, PTT and Off, with the watchdogs. Admins only.',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const tx = store.station.tx;
    const root = el('div', { class: 'ps-tx-ctl' });
    ctx.el.append(root);

    const stateEl = el('div', { class: 'ps-tx-state', role: 'status', 'aria-live': 'polite' }, [el('span', { class: 'ps-tx-state-word', text: 'OFF' }), el('span', { class: 'ps-tx-state-sub' })]);
    const alarm = el('div', { class: 'ps-tx-alarm', role: 'alert', hidden: true }, [el('span', { class: 'ps-tx-alarm-text' }),
      el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Dismiss', onclick: () => tx.dismissAlarm() })]);
    const armBtn = el('button', { class: 'ham-btn ham-btn-lg ps-tx-arm', type: 'button', text: 'Arm…' });
    const pttEl = el('button', { class: 'ham-btn-lg ps-tx-ptt', 'aria-label': 'Push to talk: transmit' });
    const offBtn = el('button', { class: 'ham-btn ham-btn-lg ham-btn-danger ps-tx-off', type: 'button', text: 'OFF', 'aria-label': 'Transmitter off (emergency stop)' });
    const takeBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Take over', hidden: true });
    const modeEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const mode = new Segmented(modeEl, { label: 'PTT mode', items: [{ value: 'toggle', label: 'Toggle' }, { value: 'hold', label: 'Hold' }], value: tx.prefs.ptt });
    const info = el('dl', { class: 'ps-kv ps-kv-small ps-tx-info' });
    const infoCells = {};
    for (const [k, label] of [['link', 'Uplink'], ['ctl', 'Controller'], ['limit', 'Time limit'], ['hb', 'Heartbeat'], ['src', 'Sources']]) {
      const dd = el('dd', { text: '—' });
      infoCells[k] = dd;
      info.append(el('dt', { text: label }), dd);
    }
    const hint = el('p', { class: 'ps-tx-hint ham-faint' });
    root.append(stateEl, alarm,
      el('div', { class: 'ps-tx-buttons' }, [armBtn, pttEl, offBtn]),
      el('div', { class: 'ps-tx-row' }, [el('span', { class: 'ps-nb-label', text: 'PTT' }), modeEl, el('span', { class: 'ham-spacer' }), takeBtn]),
      info, hint);

    // PTT: HamUI's Ptt in the chosen mode (re-made when the mode changes)
    let ptt = null;
    let pttOn = false;
    const makePtt = () => {
      ptt?.destroy();
      ptt = new Ptt(pttEl, { mode: tx.prefs.ptt === 'hold' ? 'momentary' : 'toggle', label: 'PTT', txLabel: 'ON AIR', haptics: true });
      ptt.on('ptt', async (e) => {
        const want = e.detail.on;
        pttOn = want;
        try {
          if (want && tx.txState === 'armed') await tx.onAir();
          else if (!want && tx.txState === 'on_air') await tx.release();
        } catch (err) { showError(err, want ? 'On air failed' : 'Release failed'); }
        render();
      });
    };
    makePtt();
    mode.on('change', (e) => { tx.setPrefs({ ptt: e.detail.value }); makePtt(); render(); });

    const doArm = async (force = false) => {
      try {
        const a = await tx.arm({ force });
        const hold = tx.prefs.ptt === 'hold';
        const ok = await confirmDialog(a, { holdMode: hold, secondsLeft: () => armSecondsLeft(store.state.txStatus, store.state.txArm ?? a) });
        if (!ok) { await tx.off(); return; }
        if (!hold) await tx.onAir();
      } catch (err) {
        showError(err, err.code === 'busy' ? 'The transmitter is busy' : 'Arm failed');
      }
      render();
    };
    armBtn.addEventListener('click', () => doArm(false));
    takeBtn.addEventListener('click', () => doArm(true));
    offBtn.addEventListener('click', async () => {
      try { await tx.off(); } catch (err) { showError(err, 'Off failed'); }
      render();
    });

    function render() {
      const s = store.state, slot = s.tx0, st = s.txStatus;
      const state = slot?.state ?? 'off';
      const mine = s.txMine;
      const cfg = slot?.config;
      stateEl.dataset.state = state;
      stateEl.firstChild.textContent = slot && !slot.available ? 'NOT AVAILABLE' : STATE_TEXT[state] ?? state;
      stateEl.lastChild.textContent = cfg ? `${formatMHz(cfg.freq_hz, 4)} MHz · ${formatSymRate(st?.sym_rate ?? slot?.plan?.sym_rate ?? cfg.sym_rate)} · ${modcodLabel(cfg.modcod)} · ${cfg.atten_db} dB${cfg.carrier_only ? ' · carrier only' : ''}` : '';
      root.dataset.state = state;
      const a = s.txAlarm;
      alarm.hidden = !a;
      if (a) alarm.firstChild.textContent = `${a.text} (${new Date(a.at).toLocaleTimeString()})`;

      const linkOpen = s.txLink?.state === 'open';
      const other = slot?.controller != null && !mine;
      const busy = s.txBusy;
      armBtn.disabled = !!busy || !linkOpen || !slot?.available || state !== 'off' || s.role !== 'admin';
      armBtn.textContent = busy === 'arm' ? 'Arming…' : 'Arm…';
      takeBtn.hidden = !(other && linkOpen);
      const canPtt = mine && !!s.txArm && (state === 'armed' || state === 'on_air');
      pttEl.disabled = !canPtt || (!!busy && busy !== 'on_air' && busy !== 'release');
      if (ptt && ptt.isOn !== (state === 'on_air')) {
        // follow the daemon (a watchdog, Off, another view): the button shows what is on air
        if (!(tx.prefs.ptt === 'hold' && pttOn && state === 'armed' && busy)) ptt.set(state === 'on_air', { silent: true });
      }
      if (state !== 'on_air' && state !== 'armed') pttOn = false;
      offBtn.classList.toggle('is-live', state !== 'off');
      offBtn.disabled = busy === 'off';

      const L = s.txLink || {};
      infoCells.link.textContent = L.state === 'open' ? `connected (client ${s.txClient})` : L.state === 'reconnecting' ? `reconnecting: ${L.reason}` : L.state || '—';
      infoCells.link.dataset.tone = L.state === 'open' ? 'rx' : 'warn';
      infoCells.ctl.textContent = slot?.controller == null ? 'none' : mine ? 'this browser' : `client ${slot.controller} (another browser)`;
      infoCells.ctl.dataset.tone = other ? 'warn' : '';
      infoCells.limit.textContent = state === 'on_air' && st?.timeout_left_s != null
        ? `${Math.floor(st.on_air_s ?? 0)} s on air · off in ${Math.ceil(st.timeout_left_s)} s`
        : state === 'armed' && armSecondsLeft(st, s.txArm) != null ? `armed: off in ${Math.ceil(armSecondsLeft(st, s.txArm))} s without going on air`
          : `${cfg?.timeout_s ?? '—'} s per transmission`;
      infoCells.hb.textContent = state === 'off' ? `every ${(tx.link?.heartbeatMs ?? 750) / 1000} s while armed / on air (timeout ${cfg?.heartbeat_s ?? 3} s)`
        : st?.heartbeat_age_s != null ? `last ${st.heartbeat_age_s.toFixed(2)} s ago (timeout ${cfg?.heartbeat_s ?? 3} s)` : '—';
      infoCells.hb.dataset.tone = st?.heartbeat_age_s > 1.5 && state !== 'off' ? 'warn' : '';
      const src = s.txSource;
      infoCells.src.textContent = cfg?.carrier_only ? 'carrier only: no media' : `picture ${src.video}, sound ${src.audio}${src.message ? ` — ${src.message}` : ''}`;
      infoCells.src.dataset.tone = src.video === 'error' || src.audio === 'error' ? 'warn' : '';

      hint.textContent = !slot ? 'Loading…'
        : !slot.available ? 'This bitstream has no transmitter (or [tx] enabled = false).'
          : !linkOpen ? 'Connecting the uplink…'
            : other ? 'Another browser controls the transmitter. Off works from here; Take over arms it for this browser.'
              : state === 'off' ? 'Arm opens the transmitter at full attenuation and shows what it will send; it goes on air only after you confirm.'
                : state === 'armed' ? (tx.prefs.ptt === 'hold' ? 'Hold PTT (mouse, touch or Space) to transmit.' : 'PTT goes on air; OFF ends.')
                  : 'Transmitting. Hiding or closing this page switches off.';
      ctx.setStatus(state === 'on_air' ? 'ON AIR' : state === 'armed' ? 'armed' : '');
    }

    const off = store.watch(['tx0', 'txStatus', 'txMine', 'txArm', 'txAlarm', 'txLink', 'txBusy', 'txSource', 'role'], render);
    const timer = setInterval(render, 500);
    render();
    return () => { off(); clearInterval(timer); ptt?.destroy(); mode.destroy(); };
  },
};
