// The narrowband transmitter's control card: the state (OFF / ARMED / ON
// AIR), Arm with the daemon's confirmation summary, PTT (toggle or hold),
// OFF; the mode, the dial (uplink; "TX = RX" takes it from this browser's
// receiver), attenuation and level; SSB microphone gain, compression and
// meters; the tones. Admins only (the view is not offered to users).
import { Modal, Segmented, Ptt } from 'hamui';
import { formatMHz } from '../../freq.js';
import { PANEL_MODES, modeName, armSummaryRows, inBand, meterFrac, dbfs, downlinkOfUplink, modePatch, panelMode } from '../../nbtx/plan.js';
import { el, showError, fmt } from '../util.js';

const STATE_TEXT = { off: 'OFF', armed: 'ARMED', on_air: 'ON AIR' };

/** The confirmation dialog: resolves true (go on) or false (cancel: off). */
export function confirmNbDialog(arm, { holdMode = false, rade = false } = {}) {
  return new Promise((resolve) => {
    const dlg = el('dialog', { class: 'ham-modal ps-tx-confirm', 'aria-labelledby': 'ps-nbtx-confirm-title' });
    const rows = armSummaryRows(arm.summary, { rade });
    const check = el('input', { type: 'checkbox', class: 'ps-tx-confirm-check' });
    const go = el('button', { class: 'ham-btn ham-btn-danger ps-tx-go', type: 'button', disabled: true, text: holdMode ? 'Confirm (then hold PTT)' : 'Go on air' });
    const cancel = el('button', { class: 'ham-btn', type: 'button', text: 'Cancel (off)' });
    const left = el('span', { class: 'ham-faint ps-tx-expiry' });
    const outside = rows.some(([, , tone]) => tone === 'tx');
    dlg.append(
      el('div', { class: 'ham-modal-head' }, [el('h3', { class: 'ham-modal-title', id: 'ps-nbtx-confirm-title', text: 'Confirm the narrowband transmission' })]),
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
      const s = Math.ceil((arm.expiresAt - performance.now()) / 1000);
      left.textContent = `armed: off in ${Math.max(0, s)} s without going on air`;
      if (s <= 0) { result = false; m.close(); }
    };
    tick();
    const timer = setInterval(tick, 500);
    m.on('close', () => { clearInterval(timer); m.destroy(); dlg.remove(); resolve(result); });
    m.open();
    dlg.addEventListener('cancel', (e) => { e.preventDefault(); result = false; m.close(); });
  });
}

/** A labelled number input that applies on change. */
function numField(label, { min, max, step, unit, help } = {}) {
  const input = el('input', { class: 'ham-input ham-mono', type: 'number', min, max, step, inputmode: 'decimal' });
  const root = el('div', { class: 'ham-field' }, [el('label', { text: unit ? `${label} (${unit})` : label }), input, help ? el('div', { class: 'ham-field-help', text: help }) : null]);
  return { root, input };
}

function meter(label) {
  const bar = el('span');
  const val = el('span', { class: 'ham-mono ps-nbtx-mval', text: '—' });
  const root = el('div', { class: 'ps-nbtx-meter' }, [el('span', { class: 'ps-nb-label', text: label }), el('div', { class: 'ps-tx-level' }, [bar]), val]);
  return {
    root,
    set(db, warn = false) {
      bar.style.width = `${(meterFrac(db) * 100).toFixed(1)}%`;
      bar.style.background = warn ? 'var(--ham-tx)' : '';
      val.textContent = Number.isFinite(db) ? `${db.toFixed(1)} dBFS` : '—';
    },
  };
}

export default {
  type: 'nbtx-control',
  title: 'Narrowband transmit',
  description: 'The narrowband transmitter (SSB, RADE digital voice, CW, FT8 / FT4, tones): arm, confirm, PTT, Off, frequency, power. Admins only.',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const nt = store.station.nbtx;
    const root = el('div', { class: 'ps-tx-ctl ps-nbtx-ctl' });
    ctx.el.append(root);

    const stateEl = el('div', { class: 'ps-tx-state', role: 'status', 'aria-live': 'polite' }, [el('span', { class: 'ps-tx-state-word', text: 'OFF' }), el('span', { class: 'ps-tx-state-sub' })]);
    const alarm = el('div', { class: 'ps-tx-alarm', role: 'alert', hidden: true }, [el('span'),
      el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Dismiss', onclick: () => nt.dismissAlarm() })]);
    const armBtn = el('button', { class: 'ham-btn ham-btn-lg ps-tx-arm', type: 'button', text: 'Arm…' });
    const pttEl = el('button', { class: 'ham-btn-lg ps-tx-ptt', 'aria-label': 'Push to talk: transmit' });
    const offBtn = el('button', { class: 'ham-btn ham-btn-lg ham-btn-danger ps-tx-off', type: 'button', text: 'OFF', 'aria-label': 'Narrowband transmitter off (emergency stop)' });
    const takeBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Take over', hidden: true });
    const pttModeEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const pttMode = new Segmented(pttModeEl, { label: 'PTT mode', items: [{ value: 'toggle', label: 'Toggle' }, { value: 'hold', label: 'Hold' }], value: nt.prefs.ptt });
    const modeEl = el('div', { class: 'ham-seg ham-seg-sm ps-nbtx-modes' });
    const modeSeg = new Segmented(modeEl, { label: 'Transmit mode', items: PANEL_MODES.map(([value, label]) => ({ value, label })), value: panelMode(nt.config?.mode ?? 'usb', nt.prefs.rade) });

    // frequency, power
    const freq = el('input', { class: 'ham-input ham-mono ps-nbtx-freq', type: 'text', inputmode: 'decimal', 'aria-label': 'Dial frequency, uplink MHz' });
    const syncBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'TX = RX', title: 'Put the dial where this browser\'s receiver listens (downlink - transponder offset)' });
    const follow = el('input', { type: 'checkbox', checked: !!nt.prefs.followRx });
    const downEl = el('span', { class: 'ham-faint ham-mono ps-nbtx-down' });
    const atten = numField('Attenuation', { min: 0, max: 89.75, step: 0.25, unit: 'dB' });
    const level = numField('Level', { min: -40, max: 0, step: 0.5, unit: 'dBFS', help: 'Peak IQ level' });
    // SSB
    const micGain = numField('Mic gain', { min: -30, max: 40, step: 1, unit: 'dB' });
    const comp = numField('Compression', { min: 0, max: 24, step: 1, unit: 'dB', help: '0 = off' });
    const micMeter = meter('Mic');
    const outMeter = meter('Out');
    const micInfo = el('span', { class: 'ham-faint ps-nbtx-micinfo' });
    const ssbBox = el('div', { class: 'ps-nbtx-sub' }, [el('div', { class: 'ps-form-row' }, [micGain.root, comp.root]), micMeter.root, outMeter.root, micInfo]);
    // tones
    const toneHz = numField('Tone', { min: 100, max: 3000, step: 10, unit: 'Hz' });
    const tone1 = numField('Tone 1', { min: 100, max: 3000, step: 10, unit: 'Hz' });
    const tone2 = numField('Tone 2', { min: 100, max: 3000, step: 10, unit: 'Hz' });
    const toneBox = el('div', { class: 'ps-form-row ps-nbtx-sub' }, [toneHz.root]);
    const twoBox = el('div', { class: 'ps-form-row ps-nbtx-sub' }, [tone1.root, tone2.root]);
    const info = el('dl', { class: 'ps-kv ps-kv-small ps-tx-info' });
    const cells = {};
    for (const [k, label] of [['link', 'Uplink'], ['ctl', 'Controller'], ['pa', 'PA'], ['limit', 'Time limit'], ['core', 'Queue']]) {
      const dd = el('dd', { text: '—' });
      cells[k] = dd;
      info.append(el('dt', { text: label }), dd);
    }
    const hint = el('p', { class: 'ps-tx-hint ham-faint' });
    root.append(stateEl, alarm,
      el('div', { class: 'ps-tx-buttons' }, [armBtn, pttEl, offBtn]),
      el('div', { class: 'ps-tx-row' }, [el('span', { class: 'ps-nb-label', text: 'PTT' }), pttModeEl, el('span', { class: 'ham-spacer' }), takeBtn]),
      modeEl,
      el('div', { class: 'ps-tx-row' }, [el('span', { class: 'ps-nb-label', text: 'Dial' }), freq, el('span', { text: 'MHz' }), syncBtn,
        el('label', { class: 'ham-check ps-nbtx-follow' }, [follow, ' follow RX'])]),
      downEl,
      el('div', { class: 'ps-form-row' }, [atten.root, level.root]),
      ssbBox, toneBox, twoBox, info, hint);

    const apply = async (patch) => {
      try { await nt.configure(patch); } catch (err) { showError(err, 'Not applied'); render(); }
    };
    const num = (input, key, scale = 1) => input.addEventListener('change', () => {
      const v = parseFloat(String(input.value).replace(',', '.'));
      if (Number.isFinite(v)) apply({ [key]: v * scale });
    });
    num(atten.input, 'atten_db');
    num(level.input, 'level_db');
    num(micGain.input, 'mic_gain_db');
    num(comp.input, 'compress_db');
    num(toneHz.input, 'tone_hz');
    const twoTone = () => {
      const a = parseFloat(tone1.input.value), b = parseFloat(tone2.input.value);
      if (Number.isFinite(a) && Number.isFinite(b)) apply({ two_tone_hz: [a, b] });
    };
    tone1.input.addEventListener('change', twoTone);
    tone2.input.addEventListener('change', twoTone);
    freq.addEventListener('change', () => {
      const v = parseFloat(String(freq.value).replace(',', '.'));
      if (Number.isFinite(v)) apply({ freq_hz: Math.round(v * 1e6) });
    });
    const sync = () => {
      const f = nt.dialFromReceiver();
      if (f == null) { showError(new Error('Open the receiver (Narrowband) first'), 'No receiver'); return; }
      if (f !== nt.config?.freq_hz) apply({ freq_hz: f });
    };
    syncBtn.addEventListener('click', sync);
    follow.addEventListener('change', () => { nt.setPrefs({ followRx: follow.checked }); if (follow.checked) sync(); });
    modeSeg.on('change', async (e) => {
      try { await nt.setPanelMode(e.detail.value, modePatch(e.detail.value, nt.config || {})); } catch (err) { showError(err, 'Not applied'); render(); }
    });

    let ptt = null;
    let pttOn = false;
    const makePtt = () => {
      ptt?.destroy();
      ptt = new Ptt(pttEl, { mode: nt.prefs.ptt === 'hold' ? 'momentary' : 'toggle', label: 'PTT', txLabel: 'ON AIR', haptics: true });
      ptt.on('ptt', async (e) => {
        const want = e.detail.on;
        pttOn = want;
        try {
          if (want && nt.txState === 'armed') await nt.onAir();
          else if (!want && nt.txState === 'on_air') await nt.release();
        } catch (err) { showError(err, want ? 'On air failed' : 'Release failed'); }
        render();
      });
    };
    makePtt();
    pttMode.on('change', (e) => { nt.setPrefs({ ptt: e.detail.value }); makePtt(); render(); });

    const doArm = async (force = false) => {
      try {
        if (nt.prefs.followRx) {
          const f = nt.dialFromReceiver();
          if (f != null && f !== nt.config?.freq_hz) await nt.configure({ freq_hz: f });
        }
        const a = await nt.arm({ force });
        const hold = nt.prefs.ptt === 'hold';
        const ok = await confirmNbDialog(a, { holdMode: hold, rade: nt.radeMode });
        if (!ok) { await nt.off(); return; }
        if (!hold) await nt.onAir();
      } catch (err) {
        showError(err, err.code === 'busy' ? 'The transmitter is busy' : 'Arm failed');
      }
      render();
    };
    armBtn.addEventListener('click', () => doArm(false));
    takeBtn.addEventListener('click', () => doArm(true));
    offBtn.addEventListener('click', async () => {
      try { await nt.off(); } catch (err) { showError(err, 'Off failed'); }
      render();
    });

    const setVal = (input, v) => { if (document.activeElement !== input && v != null) input.value = String(v); };

    function render() {
      const s = store.state, o = s.nbtx, st = s.nbtxStatus;
      const state = o?.state ?? 'off';
      const c = o?.config;
      const mine = s.nbtxMine;
      stateEl.dataset.state = state;
      root.dataset.state = state;
      stateEl.firstChild.textContent = o && !o.available ? 'NOT AVAILABLE' : STATE_TEXT[state] ?? state;
      const pm = c ? panelMode(c.mode, s.nbtxPrefs.rade) : null;
      stateEl.lastChild.textContent = c ? `${pm === 'rade' ? 'RADE' : modeName(c.mode)} · ${formatMHz(c.freq_hz, 6)} MHz · ${c.atten_db} dB` : '';
      const a = s.nbtxAlarm;
      alarm.hidden = !a;
      if (a) alarm.firstChild.textContent = `${a.text} (${new Date(a.at).toLocaleTimeString()})`;
      const linkOpen = s.nbtxLink?.state === 'open';
      const other = o?.controller != null && !mine;
      const busy = s.nbtxBusy;
      const dacOther = o?.dac_owner && o.dac_owner !== 'nbtx';
      armBtn.disabled = !!busy || !linkOpen || !o?.available || state !== 'off' || s.role !== 'admin' || !!dacOther || (c && !inBand(c, o.limits));
      armBtn.textContent = busy === 'arm' ? 'Arming…' : 'Arm…';
      takeBtn.hidden = !(other && linkOpen);
      const canPtt = mine && !!s.nbtxArm && (state === 'armed' || state === 'on_air');
      pttEl.disabled = !canPtt || (!!busy && busy !== 'on_air' && busy !== 'release');
      if (ptt && ptt.isOn !== (state === 'on_air')) {
        if (!(nt.prefs.ptt === 'hold' && pttOn && state === 'armed' && busy)) ptt.set(state === 'on_air', { silent: true });
      }
      if (state !== 'on_air' && state !== 'armed') pttOn = false;
      offBtn.classList.toggle('is-live', state !== 'off');
      offBtn.disabled = busy === 'off';
      if (c) {
        modeSeg.select(pm, { silent: true });
        for (const b of modeSeg.buttons) b.disabled = state === 'on_air' && b.dataset.value !== pm;
        setVal(freq, (c.freq_hz / 1e6).toFixed(6));
        const xpdr = o.limits?.xpdr_offset_hz;
        downEl.textContent = `downlink ${formatMHz(downlinkOfUplink(c.freq_hz, xpdr), 6)} MHz · signal ${formatMHz(o.rf_range_hz?.[0] ?? c.freq_hz, 6)} – ${formatMHz(o.rf_range_hz?.[1] ?? c.freq_hz, 6)}${inBand(c, o.limits) ? '' : ' · OUTSIDE THE BAND'}`;
        downEl.dataset.tone = inBand(c, o.limits) ? '' : 'tx';
        setVal(atten.input, c.atten_db);
        setVal(level.input, c.level_db);
        setVal(micGain.input, c.mic_gain_db);
        setVal(comp.input, c.compress_db);
        setVal(toneHz.input, c.tone_hz);
        setVal(tone1.input, c.two_tone_hz?.[0]);
        setVal(tone2.input, c.two_tone_hz?.[1]);
        ssbBox.hidden = !['usb', 'lsb'].includes(c.mode);
        // RADE: a linear path (its contract): no mic gain, no compression
        micGain.root.hidden = pm === 'rade';
        comp.root.hidden = pm === 'rade';
        toneBox.hidden = c.mode !== 'tone';
        twoBox.hidden = c.mode !== 'two_tone';
      }
      const mic = s.nbtxMic;
      const lv = st?.levels;
      // the daemon's mic peak (x gain) while on air; this browser's input level otherwise
      const micDb = state === 'on_air' && lv?.mic_peak_db != null ? lv.mic_peak_db : dbfs(mic.level);
      micMeter.set(micDb, !!lv?.mic_clipping || micDb > -0.5);
      outMeter.set(state === 'on_air' && lv?.out_peak_db != null ? lv.out_peak_db : -Infinity);
      const rd = s.nbtxRade;
      micInfo.textContent = pm === 'rade' && rd.state === 'error' ? `RADE: ${rd.message}`
        : pm === 'rade' && mic.state === 'live' ? `RADE V1 · microphone 48 kHz · ${rd.frames} modem frames sent · buffer ${fmt(st?.mic?.buffer_ms, 0, 'ms')} · underruns ${st?.mic?.stats?.underruns ?? 0}`
          : mic.state === 'error' ? `Microphone: ${mic.message}` : mic.state === 'live'
        ? `Microphone live · buffer ${fmt(st?.mic?.buffer_ms, 0, 'ms')} · underruns ${st?.mic?.stats?.underruns ?? 0}${lv?.compressor_db ? ` · compressor +${lv.compressor_db.toFixed(1)} dB` : ''}`
        : mic.state === 'starting' ? 'Microphone: starting…' : `Microphone off (it starts when you arm in ${pm === 'rade' ? 'RADE' : 'USB / LSB'})`;
      micInfo.dataset.tone = mic.state === 'error' || (pm === 'rade' && rd.state === 'error') ? 'warn' : '';

      const L = s.nbtxLink || {};
      cells.link.textContent = L.state === 'open' ? `connected (client ${s.nbtxClient})` : L.state === 'reconnecting' ? `reconnecting: ${L.reason}` : L.state || '—';
      cells.link.dataset.tone = L.state === 'open' ? 'rx' : 'warn';
      cells.ctl.textContent = o?.controller == null ? (dacOther ? `none (the DAC is held by ${o.dac_owner})` : 'none') : mine ? 'this browser' : `client ${o.controller} (another browser)`;
      cells.ctl.dataset.tone = other || dacOther ? 'warn' : '';
      cells.pa.textContent = state === 'on_air' ? `${st?.pa === 'on' ? 'on' : 'idle (gated)'} · ${st?.atten_db ?? '—'} dB` : `idle · ${o?.limits?.idle_atten_db ?? 89.75} dB`;
      cells.limit.textContent = state === 'on_air' && st?.timeout_left_s != null ? `${Math.floor(st.on_air_s ?? 0)} s on air · off in ${Math.ceil(st.timeout_left_s)} s`
        : state === 'armed' && st?.arm_expires_in_s != null ? `armed: off in ${Math.ceil(st.arm_expires_in_s)} s without going on air`
          : `${c?.timeout_s ?? '—'} s per transmission`;
      cells.core.textContent = st?.core ? `${fmt(st.core.queued_ms, 0, 'ms')} · underruns ${st.core.underruns}` : '—';
      hint.textContent = !o ? 'Loading…'
        : !o.available ? 'Narrowband transmit is not available (no iqtx core in this bitstream, or [nbtx] enabled = false).'
          : dacOther ? 'DATV transmit holds the transmitter: switch it off first (one transmit path at a time).'
            : !linkOpen ? 'Connecting the uplink…'
              : other ? 'Another browser controls the transmitter. Off works from here; Take over arms it for this browser.'
                : state === 'off' ? 'Arm opens the transmitter at full attenuation and shows what it will send; it goes on air only after you confirm.'
                  : state === 'armed' ? (nt.prefs.ptt === 'hold' ? 'Hold PTT (mouse, touch or Space) to transmit.' : 'PTT goes on air; OFF ends.')
                    : 'Transmitting. Hiding or closing this page switches off.';
      ctx.setStatus(state === 'on_air' ? 'ON AIR' : state === 'armed' ? 'armed' : '');
    }

    // TX follows RX: the receiver's dial moves the transmitter's (not on air)
    const followRx = () => {
      if (!nt.prefs.followRx || nt.txState === 'on_air' || store.state.nbtxBusy) return;
      const f = nt.dialFromReceiver();
      if (f != null && nt.config && f !== nt.config.freq_hz) apply({ freq_hz: f });
    };
    let followTimer = 0;
    const offs = [
      store.watch(['nbtx', 'nbtxStatus', 'nbtxMine', 'nbtxArm', 'nbtxAlarm', 'nbtxLink', 'nbtxBusy', 'nbtxMic', 'nbtxRade', 'nbtxPrefs', 'role'], render),
      store.watch(['nbWant'], () => { clearTimeout(followTimer); followTimer = setTimeout(followRx, 400); }),
    ];
    const timer = setInterval(render, 500);
    render();
    return () => { offs.forEach((f) => f()); clearInterval(timer); clearTimeout(followTimer); ptt?.destroy(); pttMode.destroy(); modeSeg.destroy(); };
  },
};
