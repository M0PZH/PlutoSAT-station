// The station page: HamUI-Dashboard with the DATV widgets, and a toolbar
// for the receive slot, connection state, login and settings.
import { Dashboard, defineWidget } from 'hamui-dashboard';
import { Segmented, Modal, theme, toast } from 'hamui';
import { Station } from '../station.js';
import { api } from '../api/rest.js';
import { probeSupport } from '../media/player.js';
import { adminDialog } from './login.js';
import { el } from './util.js';
import spectrum from './widgets/spectrum.js';
import video from './widgets/video.js';
import status from './widgets/status.js';
import constellation from './widgets/constellation.js';
import control from './widgets/control.js';
import radio from './widgets/radio.js';
import events from './widgets/events.js';

for (const w of [spectrum, video, status, constellation, control, radio, events]) defineWidget(w);

const USER_WIDGETS = ['datv-spectrum', 'datv-video', 'datv-status', 'datv-constellation', 'datv-control', 'events'];

// Desktop: 4 columns. Phones: one column, video first.
const LAYOUT_WIDE = [
  ['datv-spectrum', 'XL'], ['datv-video', 'L'], ['datv-status', 'L'],
  ['datv-control', 'L'], ['datv-constellation', 'S'], ['events', 'S'], ['radio', 'M'],
];
const LAYOUT_NARROW = [
  ['datv-video', 'L'], ['datv-status', 'L'], ['datv-spectrum', 'XL'], ['datv-constellation', 'L'],
  ['datv-control', 'L'], ['events', 'M'], ['radio', 'M'],
];
const narrowMq = matchMedia('(max-width: 600px)');

export async function startApp(root, session) {
  const station = new Station({ onLoggedOut: () => location.reload() });
  const store = station.store;
  window.plutosat = station;            // for the console and the e2e test

  root.replaceChildren();
  const banner = el('div', { class: 'ps-banner', hidden: true, role: 'status' });
  const dashEl = el('div', { class: 'ps-dash' });
  root.append(el('main', { class: 'ham-container ham-container-fluid ps-page' }, [banner, dashEl]));

  await station.start(session);

  // ---------------------------------------------------------- toolbar
  const slotEl = el('div', { class: 'ham-seg ham-seg-sm' });
  const slotSeg = new Segmented(slotEl, { label: 'Receive slot', items: [{ value: '0', label: 'RX 0' }, { value: '1', label: 'RX 1' }], value: String(store.state.slot) });
  const conn = el('span', { class: 'ham-badge ps-conn', role: 'status' }, [el('span', { class: 'ham-dot' }), el('span', { text: 'Connecting' })]);
  const retry = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Retry', hidden: true, onclick: () => station.socket.reconnectNow() });
  const roleBadge = el('span', { class: 'ham-badge' });
  const loginBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button' });
  const settingsBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Settings', onclick: () => openSettings(station) });
  const themeBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Theme', 'aria-label': 'Toggle light and dark theme', onclick: () => { theme.toggle(); try { localStorage.setItem('plutosat-theme', theme.get()); } catch { /* */ } } });

  const updateSlots = () => {
    for (const b of slotSeg.buttons) {
      const sl = store.state[`rx${b.dataset.value}`];
      b.disabled = sl ? !sl.available : b.dataset.value !== '0';
      b.title = b.disabled ? 'Not available in this bitstream' : '';
    }
  };
  slotSeg.on('change', (e) => station.saveSettings({ slot: +e.detail.value }));

  let retryTimer = 0;
  const updateConn = () => {
    const c = store.state.conn;
    clearInterval(retryTimer);
    const label = conn.lastChild;
    const set = (text, tone) => { label.textContent = text; conn.className = `ham-badge ps-conn${tone ? ` ham-badge-${tone}` : ''}`; };
    retry.hidden = c.state !== 'reconnecting';
    if (c.state === 'open') set('Live', 'rx');
    else if (c.state === 'connecting') set('Connecting…', 'warn');
    else if (c.state === 'reconnecting') {
      const tick = () => set(`Offline · retry in ${Math.max(0, Math.ceil((c.at - performance.now()) / 1000))} s`, 'tx');
      tick();
      retryTimer = setInterval(tick, 500);
    } else set(c.state, '');
  };
  const updateRole = () => {
    const role = store.state.role;
    roleBadge.textContent = role === 'admin' ? 'Admin' : 'User';
    roleBadge.className = `ham-badge${role === 'admin' ? ' ham-badge-accent' : ''}`;
    const needLogin = store.state.session?.login_required;
    loginBtn.textContent = role === 'admin' || needLogin ? 'Log out' : 'Admin login';
    loginBtn.hidden = role !== 'admin' && !needLogin && !store.state.session?.admin_available;
  };
  loginBtn.addEventListener('click', async () => {
    if (loginBtn.textContent === 'Log out') {
      await api.logout().catch(() => {});
      location.reload();
      return;
    }
    const r = await adminDialog();
    if (r) {
      store.set({ role: r.role, session: { ...store.state.session, role: r.role } });
      station.socket.reconnectNow();     // the socket's role comes from the session at the upgrade
      toast({ title: `Logged in as ${r.role}`, tone: 'rx' });
    }
  });

  // ---------------------------------------------------------- dashboard
  let dash = null;
  const build = () => {
    dash?.destroy();
    const narrow = narrowMq.matches;
    const admin = store.state.role === 'admin';
    dash = new Dashboard(dashEl, {
      store,
      title: 'PlutoSAT',
      subtitle: 'QO-100 DATV receive',
      defaultLayout: (narrow ? LAYOUT_NARROW : LAYOUT_WIDE).filter(([t]) => admin || t !== 'radio'),
      storage: `plutosat-layout-${narrow ? 'narrow' : 'wide'}`,
      widgets: admin ? [...USER_WIDGETS, 'radio'] : USER_WIDGETS,
    });
    dash.toolbarExtra.append(slotEl, conn, retry);
    const right = el('div', { class: 'ps-toolbar-right' }, [roleBadge, loginBtn, settingsBtn, themeBtn]);
    dash.toolbar.querySelector('[data-act=add]').before(right);
    dash.el.classList.toggle('is-narrow', narrow);
  };
  build();
  narrowMq.addEventListener('change', build);
  let role = store.state.role;
  store.watch(['role'], () => { if (store.state.role !== role) { role = store.state.role; build(); } updateRole(); });
  // a slot change remounts the widgets on the other slot
  store.watch(['slot'], () => { slotSeg.select(String(store.state.slot), { silent: true }); dash.setLayout(dash.getLayout(), { save: false }); });
  store.watch(['rx0', 'rx1'], updateSlots);
  store.watch(['conn'], updateConn);
  store.watch(['session'], updateRole);
  updateSlots(); updateConn(); updateRole();

  // ---------------------------------------------------------- browser support
  probeSupport().then((sup) => {
    store.support = sup;
    const notes = [];
    if (!sup.secure) notes.push('This page is not a secure context (plain HTTP to a LAN address), so the browser disables WebCodecs and AudioWorklet: no video or audio. Open the station over HTTPS, or through an SSH tunnel at http://localhost:8080.');
    else {
      if (!sup.videoDecoder) notes.push('This browser has no WebCodecs video decoder: no video (use a current Chrome, Edge or Safari).');
      if (!sup.audioDecoder) notes.push('This browser has no WebCodecs audio decoder (Safari before 26?): video only, no sound.');
    }
    if (notes.length) { banner.hidden = false; banner.replaceChildren(...notes.map((t) => el('p', { text: t }))); }
  });
  return station;
}

function openSettings(station) {
  const store = station.store;
  const dlg = el('dialog', { class: 'ham-modal ps-settings' });
  const lnb = el('input', { class: 'ham-input ham-mono', type: 'text', inputmode: 'decimal', value: String(store.state.lnbLo / 1e6) });
  const themeSel = el('select', { class: 'ham-select' }, [['dark', 'Dark'], ['light', 'Light'], ['auto', 'Follow the system']].map(([v, t]) => el('option', { value: v, text: t })));
  themeSel.value = theme.get();
  const sup = store.support;
  const yes = (b) => (b ? 'yes' : 'no');
  const supRows = sup ? [
    ['Secure context', yes(sup.secure)], ['WebCodecs video / audio', `${yes(sup.videoDecoder)} / ${yes(sup.audioDecoder)}`], ['AudioWorklet', yes(sup.worklet)],
    ...Object.entries(sup.video).map(([k, v]) => [`Video ${k}`, yes(v)]), ...Object.entries(sup.audio).map(([k, v]) => [`Audio ${k}`, yes(v)]),
  ] : [];
  const s = station.socket.stats;
  const info = store.state.info || {};
  dlg.append(
    el('div', { class: 'ham-modal-head' }, [el('h3', { class: 'ham-modal-title', text: 'Settings' }),
      el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm ham-btn-icon', type: 'button', 'data-ham-close': true, 'aria-label': 'Close', text: '×' })]),
    el('div', { class: 'ham-modal-body ham-stack' }, [
      el('div', { class: 'ham-field' }, [el('label', { text: 'LNB LO (MHz)' }), lnb,
        el('div', { class: 'ham-field-help', text: 'Downlink = IF + LNB LO. 9750 for a standard universal LNB on QO-100. Kept in this browser.' })]),
      el('div', { class: 'ham-field' }, [el('label', { text: 'Theme' }), themeSel]),
      el('h4', { text: 'This browser' }),
      el('dl', { class: 'ps-kv ps-kv-small' }, supRows.flatMap(([k, v]) => [el('dt', { text: k }), el('dd', { text: v, 'data-tone': v === 'no' ? 'warn' : '' })])),
      el('h4', { text: 'Station' }),
      el('dl', { class: 'ps-kv ps-kv-small' }, [
        ['Server', `${info.server ?? '—'} · protocol ${info.protocol ?? '—'} · ${info.hardware ?? ''}`],
        ['Link', `${s.messages} messages · ${(s.bytes / 1e6).toFixed(1)} MB · ${s.gaps} gaps · ${s.reconnects} reconnects`],
        ['Daemon clock', station.serverClock.offset == null ? 'not known (no clock in /api/info)' : `offset known ± ${(station.serverClock.rtt * 500).toFixed(1)} ms`],
        ['Daemon latency', '…'],
      ].flatMap(([k, v]) => [el('dt', { text: k }), el('dd', { text: v, class: k === 'Daemon latency' ? 'ps-daemon-lat' : null })])),
    ]),
    el('div', { class: 'ham-modal-foot' }, [el('span', { class: 'ham-spacer' }), el('button', { class: 'ham-btn ham-btn-primary', type: 'button', 'data-ham-close': true, text: 'Done' })]),
  );
  document.body.append(dlg);
  api.stats().then((st) => {
    const l = st?.media_latency;
    dlg.querySelector('.ps-daemon-lat').textContent = l ? `DMA → WebSocket: mean ${l.mean_ms} ms, p99 ${l.p99_ms} ms, max ${l.max_ms} ms (${st.clients} clients)` : '—';
  }).catch(() => { dlg.querySelector('.ps-daemon-lat').textContent = 'not available'; });
  const m = new Modal(dlg);
  m.on('close', () => {
    const v = parseFloat(String(lnb.value).replace(',', '.'));
    if (Number.isFinite(v) && v > 0) station.saveSettings({ lnbLo: v * 1e6 });
    theme.set(themeSel.value);
    try { localStorage.setItem('plutosat-theme', themeSel.value); } catch { /* */ }
    m.destroy();
    dlg.remove();
  });
  m.open();
}
