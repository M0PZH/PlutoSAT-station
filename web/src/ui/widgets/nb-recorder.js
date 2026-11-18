// Recordings: the station's background recorder (api.md 6.6). Its
// channels' state, the recorded overs (newest first: UTC, frequency,
// signal time, SNR or level, state) and a player for the selected over:
// the decoded speech (RADE) or the received audio. Admins can delete an
// over, demodulate a RADE over again, and set the recorder up (channels,
// storage limit, retention).
import { api } from '../../api/rest.js';
import { formatMHz } from '../../freq.js';
import { channelLine, fileUrl, overRow } from '../../nb/recorder.js';
import { el, showError } from '../util.js';

const MODES = [['rade', 'RADE'], ['usb', 'USB'], ['lsb', 'LSB'], ['cw', 'CW']];

export default {
  type: 'nb-recorder',
  title: 'Recordings',
  description: 'The station\'s background recorder: RADE, SSB and CW overs recorded unattended, to play back.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  mount(ctx) {
    const { store, setStatus } = ctx;
    const feed = store.station.recorder;
    const release = feed.want();
    let selected = null, source = 'speech';

    const chans = el('div', { class: 'ps-rec-chans ham-text-sm' });
    const list = el('div', { class: 'ps-rec-list' });
    const player = el('div', { class: 'ps-rec-player' });
    const settings = el('details', { class: 'ps-rec-settings', hidden: true }, [el('summary', { text: 'Recorder settings' })]);
    const form = el('div', { class: 'ps-rec-form' });
    settings.append(form);
    ctx.el.append(chans, list, player, settings);

    const admin = () => store.state.role === 'admin';

    function renderStatus() {
      const st = store.state.recStatus, lnb = store.state.lnbLo ?? 0;
      if (!st) { chans.replaceChildren(el('span', { class: 'ham-muted', text: 'loading…' })); setStatus(''); return; }
      const lines = (st.channels ?? []).map((c) => el('div', { 'data-state': c.state, text: channelLine(c, lnb) }));
      if (st.error) lines.unshift(el('div', { class: 'ham-text-danger', text: st.error }));
      if (st.rade_available === false && (st.channels ?? []).some((c) => c.mode === 'rade')) lines.push(el('div', { class: 'ham-muted', text: 'RADE is not built into this station (the daemon was built without the RADE sources): RADE channels do not record.' }));
      if (!st.channels?.length) lines.push(el('div', { class: 'ham-muted', text: 'No recorder channels.' }));
      chans.replaceChildren(...lines);
      const s = st.store || {};
      setStatus(`${s.overs ?? 0} ${s.overs === 1 ? "over" : "overs"} · ${(s.used_mb ?? 0).toFixed(1)} of ${s.max_mb} MB${st.post?.pending ? ` · ${st.post.pending} to decode` : ''}`);
      settings.hidden = !admin();
      if (!settings.open) renderForm();
    }

    function renderList() {
      const lnb = store.state.lnbLo ?? 0;
      const rows = (store.state.recOvers ?? []).map((o) => overRow(o, lnb));
      if (!rows.length) { list.replaceChildren(el('p', { class: 'ham-muted ham-text-sm', text: 'Nothing recorded yet.' })); return; }
      const tbody = el('tbody', {}, rows.map((r) => {
        const tr = el('tr', { class: r.id === selected ? 'is-selected' : '', tabIndex: 0, title: r.id }, [
          el('td', { class: 'ham-mono', text: r.time, title: `${r.date} ${r.time} UTC` }),
          el('td', { class: 'ham-mono', text: `${r.mode} ${r.mhz}` }),
          el('td', { class: 'ham-mono', text: r.duration }),
          el('td', { class: 'ham-mono', text: [r.quality, r.offset].filter(Boolean).join(' ') }),
          el('td', { 'data-tone': r.state.tone, text: r.state.text + (r.eoo ? ' · EOO' : '') }),
        ]);
        const pick = () => { selected = r.id; source = r.speech ? 'speech' : 'audio'; renderList(); renderPlayer(); };
        tr.addEventListener('click', pick);
        tr.addEventListener('keydown', (e) => { if (e.key === 'Enter') pick(); });
        return tr;
      }));
      list.replaceChildren(el('table', { class: 'ps-rec-table' }, [
        el('thead', {}, el('tr', {}, ['UTC', 'Mode / MHz', 'Signal', 'SNR / level', 'State'].map((h) => el('th', { text: h })))),
        tbody,
      ]));
    }

    let shown = null;
    function renderPlayer() {
      const o = (store.state.recOvers ?? []).find((x) => x.id === selected);
      if (!o) { player.replaceChildren(); shown = null; return; }
      const r = overRow(o, store.state.lnbLo ?? 0);
      if (source === 'speech' && !r.speech) source = 'audio';
      const key = `${o.id}/${source}/${r.speech}/${r.audio}/${admin()}`;
      if (key === shown) return;
      shown = key;
      const btn = (value, label, ok) => el('button', { class: `ham-btn ham-btn-sm ${source === value ? 'ham-btn-primary' : ''}`, type: 'button', text: label, disabled: !ok,
        onclick: () => { source = value; renderPlayer(); } });
      const audio = r.audio ? el('audio', { controls: true, preload: 'none', src: fileUrl(o.id, source === 'speech' ? 'speech.wav' : 'audio.wav') }) : el('span', { class: 'ham-muted', text: 'still recording' });
      const actions = [];
      if (admin()) {
        if (o.mode === 'rade' && o.state === 'done') {
          actions.push(el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Demodulate again', title: 'From the recorded audio, also +-90 Hz off',
            onclick: () => api.redemodOver(o.id).catch((e) => showError(e, 'Re-demodulation failed')) }));
        }
        actions.push(el('button', { class: 'ham-btn ham-btn-sm ham-btn-danger', type: 'button', text: 'Delete', disabled: o.state !== 'done',
          onclick: () => api.deleteOver(o.id).then(() => { selected = null; renderPlayer(); }).catch((e) => showError(e, 'Delete failed')) }));
      }
      player.replaceChildren(
        el('div', { class: 'ps-rec-head ham-text-sm' }, [el('b', { text: `${r.date} ${r.time} UTC` }), ` · ${r.recorder} · ${r.mode} ${r.mhz} · ${r.duration}`]),
        el('div', { class: 'ps-rec-controls' }, [o.mode === 'rade' ? btn('speech', 'Speech', r.speech) : null, btn('audio', 'Received audio', r.audio), audio, ...actions]),
      );
    }

    // ---- admin settings
    function renderForm() {
      const st = store.state.recStatus;
      if (!st?.config || !admin()) return;
      const c = st.config, lnb = store.state.lnbLo ?? 0;
      const num = (v, attrs = {}) => el('input', { class: 'ham-input ham-input-sm', type: 'number', value: String(v), ...attrs });
      const maxMb = num(c.max_mb, { min: 1, step: 100, 'aria-label': 'Storage limit, MB' });
      const days = num(c.retention_days, { min: 0, step: 1, 'aria-label': 'Retention, days' });
      const row = (ch) => {
        const en = el('input', { type: 'checkbox', checked: ch.enabled, 'aria-label': 'Enabled' });
        const id = el('input', { class: 'ham-input ham-input-sm', value: ch.id, maxLength: 16, 'aria-label': 'Name', size: 8 });
        const mode = el('select', { class: 'ham-select ham-select-sm', 'aria-label': 'Mode' }, MODES.map(([v, l]) => el('option', { value: v, text: v === 'rade' && !st.rade_available ? `${l} (not in this build)` : l, selected: v === ch.mode, disabled: v === 'rade' && !st.rade_available && v !== ch.mode })));
        const mhz = num(formatMHz(ch.freq_hz + lnb, 4), { step: 0.0001, 'aria-label': 'Downlink MHz' });
        const tr = el('tr', {}, [el('td', {}, en), el('td', {}, id), el('td', {}, mode), el('td', {}, mhz),
          el('td', {}, el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm', type: 'button', text: '×', 'aria-label': 'Remove', onclick: () => tr.remove() }))]);
        tr.read = () => ({ ...ch, enabled: en.checked, id: id.value.trim(), mode: mode.value, freq_hz: Math.round(Number(mhz.value) * 1e6 - lnb) });
        return tr;
      };
      const tbody = el('tbody', {}, c.channels.map(row));
      const add = el('button', { class: 'ham-btn ham-btn-sm', type: 'button', text: 'Add channel', onclick: () => {
        // a new channel: the daemon fills in the other settings
        tbody.append(row({ id: `rec${tbody.children.length + 1}`, enabled: false, mode: 'usb', freq_hz: c.channels[0]?.freq_hz ?? 739.640e6 }));
      } });
      const save = el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary', type: 'button', text: 'Save', onclick: async () => {
        save.disabled = true;
        try {
          const channels = [...tbody.children].map((tr) => tr.read());
          const s = await api.setRecorder({ max_mb: Number(maxMb.value), retention_days: Number(days.value), channels });
          store.set({ recStatus: s });
          settings.open = false;
          renderForm();
        } catch (e) { showError(e, 'Recorder settings'); } finally { save.disabled = false; }
      } });
      form.replaceChildren(
        el('p', { class: 'ham-muted ham-text-sm', text: 'Each enabled channel takes one of the four narrowband receivers. RADE records while in sync (and decodes later); USB, LSB and CW record while the signal is over the noise floor. The oldest recordings go first when the limit is reached.' }),
        el('table', { class: 'ps-rec-chtable' }, [el('thead', {}, el('tr', {}, ['On', 'Name', 'Mode', 'Downlink MHz', ''].map((h) => el('th', { text: h })))), tbody]),
        el('div', { class: 'ps-rec-store' }, [el('label', {}, ['Limit MB ', maxMb]), el('label', {}, ['Keep days ', days]), add, save]),
      );
    }

    const offs = [
      store.watch(['recStatus', 'lnbLo', 'role'], () => { renderStatus(); renderPlayer(); }),
      store.watch(['recOvers', 'lnbLo'], () => { renderList(); renderPlayer(); }),
    ];
    renderStatus();
    renderList();
    return () => { offs.forEach((f) => f()); release(); };
  },
};
