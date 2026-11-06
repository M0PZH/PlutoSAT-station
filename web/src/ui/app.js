// The station page: three views, each a HamUI-Dashboard ("DATV RX": the DATV
// widgets; "Narrowband": the NB transponder and this browser's receiver;
// "DATV TX", admins only: the transmitter), and a toolbar for the view, the
// receive slot, connection state, the ON AIR indicator with Off, login and
// settings. Entering the Narrowband view opens a receiver (nb.open), leaving
// it closes it; the TX view connects the uplink (/ws/tx).
import { Dashboard, defineWidget } from 'hamui-dashboard';
import { Segmented, Modal, theme, toast } from 'hamui';
import { Station } from '../station.js';
import { api } from '../api/rest.js';
import { probeSupport } from '../media/player.js';
import { adminDialog } from './login.js';
import { withDisplayDefaults } from './scope.js';
import { el, showError } from './util.js';
import { unavailableReason } from '../freq.js';
import spectrum from './widgets/spectrum.js';
import { addWidgetOnce, migrateBufferMode } from './layout-upgrade.js';
import { Theatre } from './theatre.js';
import channelLevel from './widgets/channel-level.js';
import video from './widgets/video.js';
import status from './widgets/status.js';
import constellation from './widgets/constellation.js';
import control from './widgets/control.js';
import radio from './widgets/radio.js';
import events from './widgets/events.js';
import nbOverview from './widgets/nb-overview.js';
import nbReceiver from './widgets/nb-receiver.js';
import nbZoom from './widgets/nb-zoom.js';
import nbUsers from './widgets/nb-users.js';
import nbDecodes from './widgets/nb-decodes.js';
import nbRecorder from './widgets/nb-recorder.js';
import txControl from './widgets/tx-control.js';
import txSettings from './widgets/tx-settings.js';
import txSource from './widgets/tx-source.js';
import txStatus from './widgets/tx-status.js';
import { beaconBadge } from './beacon.js';
import txPlan from './widgets/tx-plan.js';
import txPreview from './widgets/tx-preview.js';
import nbtxControl from './widgets/nbtx-control.js';
import nbtxCw from './widgets/nbtx-cw.js';
import nbtxFt8 from './widgets/nbtx-ft8.js';
import { DEFAULT_S_CAL_DB, DEFAULT_SSB_PITCH } from '../nb/tuning.js';

const widgetDefinitions = [spectrum, channelLevel, video, status, constellation, control, radio, events, nbOverview, nbReceiver, nbZoom, nbUsers, nbDecodes, nbRecorder,
  txControl, txSettings, txSource, txStatus, txPlan, txPreview, nbtxControl, nbtxCw, nbtxFt8];

// Desktop: 4 columns. Phones: one column, video (DATV) / waterfall + receiver (NB) first;
// the FT8 / FT4 decodes have a card on desktops and open under the receiver's S-meter on phones.
const VIEWS = {
  datv: {
    label: 'DATV RX', subtitle: 'QO-100 DATV receive', storage: 'plutosat-layout',
    widgets: ['datv-spectrum', 'datv-channel-level', 'datv-video', 'datv-status', 'datv-constellation', 'datv-control', 'events'],
    wide: [['datv-spectrum', 'XL'], ['datv-channel-level', 'M'], ['datv-video', 'L'], ['datv-status', 'L'],
      ['datv-control', 'L'], ['datv-constellation', 'S'], ['events', 'S'], ['radio', 'M']],
    narrow: [['datv-video', 'L'], ['datv-channel-level', 'M'], ['datv-status', 'L'], ['datv-spectrum', 'XL'], ['datv-constellation', 'L'],
      ['datv-control', 'L'], ['events', 'M'], ['radio', 'M']],
  },
  nb: {
    label: 'Narrowband', subtitle: 'QO-100 narrowband receive', storage: 'plutosat-nb-layout',
    widgets: ['nb-overview', 'nb-receiver', 'nb-zoom', 'nb-decodes', 'nb-users', 'nb-recorder', 'events'],
    wide: [['nb-overview', 'XL'], ['nb-receiver', 'L'], ['nb-zoom', 'L'], ['nb-decodes', 'L'], ['nb-users', 'M'], ['nb-recorder', 'L'], ['events', 'M'], ['radio', 'M']],
    narrow: [['nb-overview', 'M'], ['nb-receiver', 'L'], ['nb-zoom', 'M'], ['nb-users', 'M'], ['nb-recorder', 'L'], ['events', 'M'], ['radio', 'M']],
  },
  nbtx: {
    label: 'NB TX', subtitle: 'QO-100 narrowband transmit', storage: 'plutosat-nbtx-layout', admin: true,
    widgets: ['nbtx-control', 'nb-overview', 'nb-receiver', 'nbtx-ft8', 'nbtx-cw', 'nb-decodes', 'events'],
    wide: [['nbtx-control', 'L'], ['nb-overview', 'XL'], ['nb-receiver', 'L'], ['nbtx-ft8', 'L'], ['nbtx-cw', 'M'], ['events', 'M'], ['radio', 'M']],
    narrow: [['nbtx-control', 'L'], ['nb-receiver', 'L'], ['nbtx-ft8', 'L'], ['nbtx-cw', 'M'], ['nb-overview', 'M'], ['events', 'M']],
  },
  tx: {
    label: 'DATV TX', subtitle: 'QO-100 DATV transmit', storage: 'plutosat-tx-layout', admin: true,
    widgets: ['tx-control', 'tx-preview', 'tx-source', 'tx-settings', 'tx-status', 'tx-plan', 'events'],
    wide: [['tx-control', 'L'], ['tx-preview', 'L'], ['tx-source', 'L'], ['tx-settings', 'L'], ['tx-status', 'L'], ['tx-plan', 'L'], ['events', 'M'], ['radio', 'M']],
    narrow: [['tx-control', 'L'], ['tx-preview', 'L'], ['tx-source', 'L'], ['tx-settings', 'L'], ['tx-status', 'L'], ['tx-plan', 'L'], ['events', 'M']],
  },
};
const viewsFor = (admin) => Object.entries(VIEWS).filter(([, v]) => admin || !v.admin);
/** The view to show: the chosen one if it exists and the role may see it, else DATV RX. */
const effectiveView = (view, admin) => (VIEWS[view] && (admin || !VIEWS[view].admin) ? view : 'datv');
const narrowMq = matchMedia('(max-width: 600px)');

export async function startApp(root, session) {
  const station = new Station({ onLoggedOut: () => location.reload() });
  const store = station.store;
  for (const w of widgetDefinitions) defineWidget(withDisplayDefaults(w, store));
  window.plutosat = station;            // for the console and the e2e test

  root.replaceChildren();
  const banner = el('div', { class: 'ps-banner', hidden: true, role: 'status' });
  const dashEl = el('div', { class: 'ps-dash' });
  root.append(el('main', { class: 'ham-container ham-container-fluid ps-page' }, [banner, dashEl]));

  await station.start(session);

  // ---------------------------------------------------------- toolbar
  const viewEl = el('div', { class: 'ham-seg ham-seg-sm ps-view' });
  let viewSeg = null;
  // the TX view only for admins (the daemon refuses /ws/tx below admin anyway)
  const makeViewSeg = () => {
    viewSeg?.destroy();
    viewEl.replaceChildren();
    const admin = store.state.role === 'admin';
    viewSeg = new Segmented(viewEl, { label: 'View', items: viewsFor(admin).map(([value, v]) => ({ value, label: v.label })), value: effectiveView(store.state.view, admin) });
    viewSeg.on('change', (e) => {
      // the click is a user gesture: start the receiver's sound inside it (autoplay rules)
      if (e.detail.value === 'nb' || e.detail.value === 'nbtx') station.nb.startAudio().catch(() => {});
      station.saveSettings({ view: e.detail.value });
    });
  };
  makeViewSeg();
  // ON AIR, everywhere (any view, any role); Off for admins
  const onAir = el('span', { class: 'ps-onair', role: 'status', hidden: true });
  const onAirOff = el('button', { class: 'ham-btn ham-btn-sm ham-btn-danger ps-onair-off', type: 'button', text: 'TX OFF', hidden: true,
    onclick: () => {
      const fail = (err) => toast({ title: 'Off failed', body: err.message, tone: 'error' });
      if ((store.state.tx0?.state ?? 'off') !== 'off') station.tx.off().catch(fail);
      if ((store.state.nbtx?.state ?? 'off') !== 'off') station.nbtx.off().catch(fail);
    } });
  const updateOnAir = () => {
    // DATV or narrowband transmit (one at a time): the more active state
    const rank = { off: 0, armed: 1, on_air: 2 };
    const a = store.state.tx0?.state ?? 'off', b = store.state.nbtx?.state ?? 'off';
    const st = (rank[b] ?? 0) > (rank[a] ?? 0) ? b : a;
    onAir.hidden = st === 'off';
    onAir.dataset.state = st;
    onAir.textContent = st === 'on_air' ? 'ON AIR' : 'TX ARMED';
    onAirOff.hidden = st === 'off' || store.state.role !== 'admin';
    document.body.classList.toggle('ps-is-on-air', st === 'on_air');
  };
  const slotEl = el('div', { class: 'ham-seg ham-seg-sm' });
  const slotSeg = new Segmented(slotEl, { label: 'Receive slot', items: [{ value: '0', label: 'RX 0' }, { value: '1', label: 'RX 1' }], value: String(store.state.slot) });
  const conn = el('span', { class: 'ham-badge ps-conn', role: 'status' }, [el('span', { class: 'ham-dot' }), el('span', { text: 'Connecting' })]);
  const retry = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Retry', hidden: true, onclick: () => station.socket.reconnectNow() });
  // the beacon lock (api.md 6.7): shown while it is enabled
  const beacon = el('span', { class: 'ham-badge ps-beacon', role: 'status', hidden: true });
  station.want(['beacon']);
  const updateBeacon = () => {
    const b = beaconBadge(store.state.beacon);
    beacon.hidden = !b;
    if (!b) return;
    beacon.textContent = b.text;
    beacon.title = b.title;
    beacon.className = `ham-badge ps-beacon ham-badge-${b.tone}`;
  };
  const roleBadge = el('span', { class: 'ham-badge' });
  const loginBtn = el('button', { class: 'ham-btn ham-btn-sm', type: 'button' });
  const settingsBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Settings', onclick: () => openSettings(station) });
  const theatreBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost ps-theatre-btn', type: 'button', text: 'Theatre', title: 'Theatre mode (T)', onclick: () => enterTheatre() });
  const themeBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Theme', 'aria-label': 'Toggle light and dark theme', onclick: () => { theme.toggle(); try { localStorage.setItem('plutosat-theme', theme.get()); } catch { /* */ } } });

  const updateSlots = () => {
    for (const b of slotSeg.buttons) {
      const n = +b.dataset.value, sl = store.state[`rx${n}`];
      b.disabled = sl ? !sl.available : n !== 0;
      // a running slot is marked (two slots with RX core 2.0)
      b.classList.toggle('ps-slot-running', !!sl?.running);
      b.title = b.disabled ? unavailableReason(n, store.state.info || {}) : sl?.running ? `RX ${n} is running` : `RX ${n} is stopped`;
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
  let theatre = null;
  const main = root.querySelector('main');
  const build = () => {
    dash?.destroy();
    dash = null;
    if (theatre?.isOpen) return;        // the dashboard is rebuilt when the theatre closes
    const narrow = narrowMq.matches;
    const admin = store.state.role === 'admin';
    const view = effectiveView(store.state.view, admin);
    const v = VIEWS[view];
    const storageKey = `${v.storage}-${narrow ? 'narrow' : 'wide'}`;
    migrateBufferMode(storageKey);
    if (view === 'datv') addWidgetOnce(storageKey, 'datv-channel-level', { after: narrow ? 'datv-video' : 'datv-spectrum', size: 'M' });
    dash = new Dashboard(dashEl, {
      store,
      title: 'PlutoSAT',
      subtitle: v.subtitle,
      defaultLayout: (narrow ? v.narrow : v.wide).filter(([t]) => admin || t !== 'radio'),
      storage: storageKey,
      widgets: admin ? [...v.widgets, 'radio'] : v.widgets,
    });
    dash.toolbarExtra.append(viewEl, ...(view === 'datv' ? [slotEl] : []), conn, retry, beacon, onAir, onAirOff);
    const right = el('div', { class: 'ps-toolbar-right' }, [roleBadge, loginBtn, settingsBtn, ...(view === 'datv' ? [theatreBtn] : []), themeBtn]);
    dash.toolbar.querySelector('[data-act=add]').before(right);
    dash.el.classList.toggle('is-narrow', narrow);
    dash.el.dataset.view = view;
    // the narrowband receiver lives while its view is shown
    if (view === 'nb' || view === 'nbtx') station.nb.enter(); else station.nb.leave();
    if (view === 'tx') station.tx.enter(); else station.tx.leave();
    if (view === 'nbtx') station.nbtx.enter(); else station.nbtx.leave();
  };
  build();
  narrowMq.addEventListener('change', build);

  // ---------------------------------------------------------- theatre (DATV RX)
  // The dashboard (and its players) goes while the theatre shows the pictures;
  // the connection badge and ON AIR move into the theatre's top bar.
  const enterTheatre = () => {
    if (theatre?.isOpen || effectiveView(store.state.view, store.state.role === 'admin') !== 'datv') return;
    dash?.destroy();
    dash = null;
    main.inert = true;
    theatre = new Theatre(station, { chrome: { conn, retry, onAir, onAirOff }, onLeave: () => { main.inert = false; build(); } });
    theatre.open();
  };
  document.addEventListener('keydown', (e) => {
    if (e.key.toLowerCase() !== 't' || e.altKey || e.ctrlKey || e.metaKey || e.defaultPrevented) return;
    if (e.target.closest?.('input, select, textarea, [contenteditable], [role="slider"], dialog')) return;
    if (theatre?.isOpen || document.querySelector('dialog[open]')) return;
    e.preventDefault();
    enterTheatre();
  });
  store.watch(['view'], () => { viewSeg.select(effectiveView(store.state.view, store.state.role === 'admin'), { silent: true }); build(); });
  let role = store.state.role;
  store.watch(['role'], () => { if (store.state.role !== role) { role = store.state.role; makeViewSeg(); build(); } updateRole(); updateOnAir(); });
  store.watch(['tx0', 'nbtx'], updateOnAir);
  // a slot change remounts the widgets on the other slot
  store.watch(['slot'], () => { slotSeg.select(String(store.state.slot), { silent: true }); dash?.setLayout(dash.getLayout(), { save: false }); });
  store.watch(['rx0', 'rx1', 'info'], updateSlots);
  store.watch(['spectrumCfg'], () => dash?.refreshOptions(['datv-spectrum', 'nb-overview', 'nb-zoom']));
  store.watch(['conn'], updateConn);
  store.watch(['beacon'], updateBeacon);
  store.watch(['session'], updateRole);
  updateSlots(); updateConn(); updateRole(); updateOnAir(); updateBeacon();

  // ---------------------------------------------------------- browser support
  probeSupport().then((sup) => {
    store.support = sup;
    const notes = [];
    if (!sup.secure) notes.push(`This page is not a secure context (plain HTTP to a LAN address), so the browser disables WebCodecs and AudioWorklet: no video or audio. Open the station over HTTPS instead: https://${location.hostname}/ (the station serves it with a self-signed certificate; accept it once in this browser).`);
    else {
      if (!sup.videoDecoder) notes.push('This browser has no WebCodecs video decoder: no video (use a current Chrome, Edge or Safari).');
      if (!sup.audioDecoder) notes.push(sup.worklet && sup.audio?.MP2
        ? 'This browser has no WebCodecs audio decoder. MPEG Layer II audio uses the software decoder; other audio codecs may be unavailable.'
        : 'This browser cannot play audio: WebCodecs audio and the MP2 software playback path are unavailable.');
    }
    if (notes.length) { banner.hidden = false; banner.replaceChildren(...notes.map((t) => el('p', { text: t }))); }
  });
  return station;
}

function openSettings(station) {
  const store = station.store;
  const dlg = el('dialog', { class: 'ham-modal ps-settings' });
  const fromStation = store.state.lnbLoSource === 'station';
  const lnb = el('input', { class: 'ham-input ham-mono', type: 'text', inputmode: 'decimal', value: String(store.state.lnbLo / 1e6), disabled: fromStation });
  const sCal = el('input', { class: 'ham-input ham-mono', type: 'number', step: 1, min: -80, max: 40, value: String(store.state.sCalDb ?? DEFAULT_S_CAL_DB) });
  const pitch = el('input', { class: 'ham-input ham-mono', type: 'number', step: 50, min: 300, max: 2500, value: String(store.state.ssbPitch ?? DEFAULT_SSB_PITCH) });
  const myCall = el('input', { class: 'ham-input ham-mono', type: 'text', autocapitalize: 'characters', autocomplete: 'off', spellcheck: 'false', maxlength: 12, placeholder: 'e.g. M0ABC', value: store.state.myCall || '' });
  const themeSel = el('select', { class: 'ham-select' }, [['dark', 'Dark'], ['light', 'Light'], ['auto', 'Follow the system']].map(([v, t]) => el('option', { value: v, text: t })));
  themeSel.value = theme.get();
  const sup = store.support;
  const yes = (b) => (b ? 'yes' : 'no');
  const supRows = sup ? [
    ['Secure context', yes(sup.secure)], ['WebCodecs video / audio', `${yes(sup.videoDecoder)} / ${yes(sup.audioDecoder)}`], ['AudioWorklet', yes(sup.worklet)],
    ...Object.entries(sup.video).map(([k, v]) => [`Video ${k}`, yes(v)]), ...Object.entries(sup.audio).map(([k, v]) => [`Audio ${k}`, `${yes(v)}${sup.audioBackends?.[k] ? ` · ${sup.audioBackends[k]}` : ''}`]),
  ] : [];
  const s = station.socket.stats;
  const info = store.state.info || {};
  dlg.append(
    el('div', { class: 'ham-modal-head' }, [el('h3', { class: 'ham-modal-title', text: 'Settings' }),
      el('button', { class: 'ham-btn ham-btn-ghost ham-btn-sm ham-btn-icon', type: 'button', 'data-ham-close': true, 'aria-label': 'Close', text: '×' })]),
    el('div', { class: 'ham-modal-body ham-stack' }, [
      el('div', { class: 'ham-field' }, [el('label', { text: 'LNB LO (MHz)' }), lnb,
        el('div', { class: 'ham-field-help', text: fromStation
          ? 'Downlink = IF + LNB LO. Set by the station (radio.lnb_lo_hz) for everyone; an admin changes it in the Radio card.'
          : 'Downlink = IF + LNB LO. 9750 for a standard universal LNB on QO-100. The station does not report one, so it is kept in this browser.' })]),
      el('h4', { text: 'Narrowband' }),
      el('div', { class: 'ps-form-row' }, [
        el('div', { class: 'ham-field' }, [el('label', { text: 'S-meter calibration (dB)' }), sCal,
          el('div', { class: 'ham-field-help', text: `dBm = dBFS + this. Default ${DEFAULT_S_CAL_DB}: the band noise of the simulated transponder reads S1-S2 in USB 2.7 kHz. Set it so that your empty band reads S1-S2.` })]),
        el('div', { class: 'ham-field' }, [el('label', { text: 'SSB click pitch (Hz)' }), pitch,
          el('div', { class: 'ham-field-help', text: 'A click on the waterfall in USB / LSB puts the signal at this audio frequency (CW: at the CW pitch).' })]),
      ]),
      el('div', { class: 'ham-field' }, [el('label', { text: 'My callsign' }), myCall,
        el('div', { class: 'ham-field-help', text: 'FT8 / FT4: messages to this call are highlighted in the decode list, and hashed calls (<...>) to it resolve. Kept in this browser.' })]),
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
  if (store.state.role === 'admin') {
    const d = store.state.spectrumCfg?.display ?? { auto: true, min_db: -110, max_db: -40, wf_min_db: -103, wf_max_db: -48 };
    const fields = {};
    const automatic = el('input', { type: 'checkbox', checked: d.auto });
    const section = el('div', { class: 'ham-stack' }, [el('h4', { text: 'Station spectrum defaults' }),
      el('label', { class: 'ham-switch' }, [automatic, ' Automatic levels'])]);
    for (const [key, label] of [['min_db', 'Spectrum minimum'], ['max_db', 'Spectrum maximum'], ['wf_min_db', 'Waterfall minimum'], ['wf_max_db', 'Waterfall maximum'], ['occupancy_threshold_db', 'Occupied threshold'], ['occupancy_hysteresis_db', 'Occupied hysteresis']]) {
      const occupancy = key.startsWith('occupancy_');
      fields[key] = el('input', { type: 'number', class: 'ham-input ham-mono', min: occupancy ? 0 : -200, max: occupancy ? key === 'occupancy_threshold_db' ? 60 : 30 : 40, step: occupancy ? 0.1 : 1, value: d[key] ?? (key === 'occupancy_threshold_db' ? 3 : 2), 'aria-label': label });
      section.append(el('div', { class: 'ham-field' }, [el('label', { text: `${label} (${occupancy ? 'dB' : 'dBFS'})` }), fields[key]]));
    }
    const save = el('button', { class: 'ham-btn', type: 'button', text: 'Apply station defaults', onclick: async () => {
      save.disabled = true;
      try {
        const display = { auto: automatic.checked, ...Object.fromEntries(Object.entries(fields).map(([k, v]) => [k, Number(v.value)])) };
        const config = await api.setSpectrum({ display });
        store.set({ spectrumCfg: config });
        toast({ title: 'Spectrum defaults applied', body: 'Used by widgets set to Server defaults. Save them in the daemon config to keep them after a restart.' });
      } catch (err) { showError(err); } finally { save.disabled = false; }
    } });
    section.append(save);
    dlg.querySelector('.ham-modal-body').append(section);
  }
  document.body.append(dlg);
  api.stats().then((st) => {
    const l = st?.media_latency;
    const n = st?.nb_audio_latency;
    dlg.querySelector('.ps-daemon-lat').textContent = [l ? `DATV DMA → WebSocket: mean ${l.mean_ms} ms, p99 ${l.p99_ms} ms, max ${l.max_ms} ms (${st.clients} clients)` : '',
      n?.count ? `NB audio ring → WebSocket: mean ${n.mean_ms} ms, p99 ${n.p99_ms} ms` : ''].filter(Boolean).join(' · ') || '—';
  }).catch(() => { dlg.querySelector('.ps-daemon-lat').textContent = 'not available'; });
  const m = new Modal(dlg);
  m.on('close', () => {
    const v = parseFloat(String(lnb.value).replace(',', '.'));
    if (!fromStation && Number.isFinite(v) && v > 0) station.saveSettings({ lnbLoOverride: v * 1e6 });
    const c = parseFloat(sCal.value), p = parseFloat(pitch.value);
    const call = myCall.value.trim().toUpperCase();
    if (/^[A-Z0-9/]{0,12}$/.test(call) && call !== (store.state.myCall || '')) station.saveSettings({ myCall: call });
    station.saveSettings({
      sCalDb: Number.isFinite(c) && c !== DEFAULT_S_CAL_DB ? Math.max(-80, Math.min(40, c)) : null,
      ssbPitch: Number.isFinite(p) && p !== DEFAULT_SSB_PITCH ? Math.max(300, Math.min(2500, p)) : null,
    });
    theme.set(themeSel.value);
    try { localStorage.setItem('plutosat-theme', themeSel.value); } catch { /* */ }
    m.destroy();
    dlg.remove();
  });
  m.open();
}
