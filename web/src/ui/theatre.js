// Theatre mode of the DATV RX view: the pictures fill the window (always
// dark), with a top bar (connection, ON AIR, the RX 0 / RX 1 switch, full
// screen, leave) and a bottom sheet: a peek line of the selected slot and,
// opened, the receiver widgets in tabs. One picture per running slot (two
// only when both run); the RX switch and a click on a picture select a slot
// (HamUI VideoStage.pick: pressing the selected one again closes it). The
// selected picture is store.state.slot and has the sound; the other is muted.
// Keys: T enters (app.js), Esc leaves, I cycles the sheet, 0 / 1 pick a slot,
// F full screen; a double click / tap on a picture makes it full screen.
import { VideoStage, BottomSheet, LockStatus, Tabs, dvbs2 } from 'hamui';
import { widgets, resolveOptions } from 'hamui-dashboard';
import { mountSlotVideo } from './slot-video.js';
import { el, kvGrid } from './util.js';
import { unavailableReason, modcodLabel } from '../freq.js';
import {
  SLOTS, SHEET_SNAPS, SHEET_SNAPS_NARROW_PEEK, TABS, runningOf, entrySlot, stageVisible, overridesFrom, slotButton, peekLine, theatreKey, loadPrefs, savePrefs, PREFS_KEY,
} from './theatre-logic.js';
import './theatre.css';

const IDLE_MS = 3000;
const WIDGET_PREFS_KEY = 'plutosat-theatre-widgets';
const VIDEO_EXTRA = 44;                  // VideoPanel's control bar under each picture

/**
 * A dashboard widget mounted outside the dashboard (a theatre tab): the same
 * ctx, options resolved from `saved`, setOptions() kept in `saved`.
 */
function hostWidget(type, host, store, { size, saved = {}, onSaved = () => {} }) {
  const def = widgets.get(type);
  let handle = null, ac = null, ctx = null;
  const statusEl = el('span', { class: 'ps-th-wstatus ham-faint' });
  const body = el('div', { class: `ps-th-wbody${def.flush ? ' is-flush' : ''}` });
  host.replaceChildren(el('div', { class: 'ps-th-whead' }, [el('h4', { text: def.title }), statusEl]), body);
  host.dataset.type = type;
  const unmount = () => {
    ac?.abort();
    try { handle?.destroy?.(); } catch (err) { console.error(err); }
    handle = null; ac = null;
  };
  const mount = () => {
    unmount();
    body.replaceChildren();
    statusEl.textContent = '';
    ac = new AbortController();
    ctx = {
      id: type, el: body, size, options: resolveOptions(def, size, saved), store, signal: ac.signal,
      setStatus: (t) => { statusEl.textContent = t ?? ''; },
      setTitle: () => {}, haptic: () => {},
      dashboard: { setOptions: (_id, patch, meta = { source: 'user' }) => setOptions(patch, meta) },
    };
    try {
      const r = def.mount(ctx);
      handle = typeof r === 'function' ? { destroy: r } : r && typeof r === 'object' ? r : {};
    } catch (err) {
      console.error(`theatre: widget "${type}" failed to mount`, err);
      body.replaceChildren(el('div', { class: 'ps-empty', text: `${def.title} could not be shown.` }));
      handle = {};
    }
  };
  const apply = (meta) => {
    if (!handle) return;
    const prev = ctx.options, next = resolveOptions(def, size, saved);
    if (handle.update) {
      let ok = false;
      try { ok = handle.update(next, prev, meta) !== false; } catch (err) { console.error(err); }
      if (ok) { ctx.options = next; return; }
    }
    mount();
  };
  function setOptions(patch, meta) {
    for (const [k, v] of Object.entries(patch)) { if (v === undefined) delete saved[k]; else saved[k] = v; }
    onSaved(saved);
    apply(meta);
  }
  mount();
  return { mount, refresh: () => apply({ source: 'defaults' }), destroy: () => { unmount(); host.replaceChildren(); } };
}

/** A card's saved options in the dashboard's stored layout (the theatre starts from them). */
function dashboardOptions(type) {
  for (const key of ['plutosat-layout-wide', 'plutosat-layout-narrow']) {
    try {
      const item = JSON.parse(localStorage.getItem(key))?.items?.find((i) => i.type === type);
      // `_height` was the card height before HamUI-Dashboard 5d5709b (now the
      // layout's `h`); it is not an option of the widget
      if (item?.options) { const { _height, ...o } = item.options; return o; }
    } catch { /* storage blocked or corrupt */ }
  }
  return {};
}

export class Theatre {
  /**
   * @param station the Station
   * @param chrome {conn, retry, onAir, onAirOff}: the app's toolbar elements, moved into the top bar while open
   * @param onLeave called after the theatre closed itself (Esc, the Leave button)
   */
  constructor(station, { chrome = {}, onLeave = () => {} } = {}) {
    this.station = station;
    this.store = station.store;
    this.chrome = chrome;
    this.onLeave = onLeave;
    this.offs = [];
  }

  get isOpen() { return !!this.root; }

  open() {
    if (this.root) return;
    const { store, station } = this;
    let hasPrefs = false;
    try { hasPrefs = localStorage.getItem(PREFS_KEY) != null; } catch { /* */ }
    this.prefs = loadPrefs();
    if (!hasPrefs) {
      // the first time: the video card's buffering
      const v = dashboardOptions('datv-video');
      if (v.bufferMode === 'auto' || v.bufferMode === 'custom') this.prefs.bufferMode = v.bufferMode;
      if (Number.isFinite(v.audioTarget)) this.prefs.audioTarget = v.audioTarget;
    }
    try { this.widgetPrefs = JSON.parse(localStorage.getItem(WIDGET_PREFS_KEY)) || {}; } catch { this.widgetPrefs = {}; }
    this.overrides = Array(SLOTS).fill(null);
    this.videos = new Map();             // slot -> mountSlotVideo handle
    this.autoMuted = new Set();          // slots muted because they are not selected
    this.tabWidgets = [];

    const slot = entrySlot(store.state.slot, runningOf(store.state));
    if (slot !== store.state.slot) station.saveSettings({ slot });

    // ------------------------------------------------------------ top bar
    const rxBtns = Array.from({ length: SLOTS }, (_, i) => el('button', { type: 'button', 'data-slot': i, text: `RX ${i}`,
      onclick: () => this.pick(i) }));
    this.rxBtns = rxBtns;
    this.fsBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost ps-th-fs', type: 'button', text: 'Full screen', onclick: () => this.toggleFullscreen() });
    const leave = el('button', { class: 'ham-btn ham-btn-sm ps-th-leave', type: 'button', title: 'Leave theatre (Esc)', onclick: () => this.leave() },
      ['Leave', el('span', { class: 'ps-th-long', text: ' theatre' }), ' ', el('kbd', { text: 'Esc' })]);
    const { conn, retry, onAir, onAirOff } = this.chrome;
    this.top = el('header', { class: 'ps-th-top' }, [
      el('div', { class: 'ps-brand ps-th-brand' }, [el('span', { class: 'ps-logo', 'aria-hidden': 'true' }), el('b', { text: 'PlutoSAT' }),
        el('span', { class: 'ham-faint', text: 'DATV RX · theatre' })]),
      ...[conn, retry, onAir, onAirOff].filter(Boolean),
      el('span', { class: 'ham-spacer' }),
      el('div', { class: 'ham-seg ham-seg-sm ps-th-rx', role: 'group', 'aria-label': 'Receive slot' }, rxBtns),
      this.fsBtn, leave,
    ]);

    // ------------------------------------------------------------ stage
    const stageEl = el('div', { class: 'ps-th-stage' });
    // ------------------------------------------------------------ sheet
    this.peek = this.buildPeek();
    const tabBar = el('div', { class: 'ps-th-tabs' });
    const panels = el('div', { class: 'ps-th-panels' });
    this.panels = {};
    for (const [key, label] of TABS) {
      tabBar.append(el('button', { role: 'tab', type: 'button', 'aria-controls': `ps-th-tab-${key}`, 'data-tab': key, text: label }));
      this.panels[key] = el('div', { class: 'ps-th-panel', id: `ps-th-tab-${key}`, 'data-tab': key, hidden: true });
      panels.append(this.panels[key]);
    }
    const sheetEl = el('section', { class: 'ps-th-sheet', 'aria-label': 'Receiver panel' }, [this.peek.root, tabBar, panels]);

    this.root = el('div', { class: 'ps-theatre', 'data-theme': 'dark', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'DATV RX theatre' },
      [this.top, stageEl, sheetEl]);
    document.body.append(this.root);
    document.documentElement.classList.add('ps-theatre-on');

    this.stage = new VideoStage(stageEl, { count: SLOTS, extra: VIDEO_EXTRA, selected: store.state.slot,
      visible: stageVisible({ running: runningOf(store.state), overrides: this.overrides, slot: store.state.slot }), label: 'RX' });
    const onStage = (e) => { if (e.target === stageEl && e.detail?.source === 'user') this.fromStage(); };
    this.offs.push(this.stage.on('select', onStage), this.stage.on('change', onStage));
    stageEl.addEventListener('pointerdown', () => this.soundGesture(), true);

    // phones: the peek line wraps to more rows
    const snaps = matchMedia('(max-width: 600px)').matches ? { ...SHEET_SNAPS, peek: SHEET_SNAPS_NARROW_PEEK } : SHEET_SNAPS;
    this.sheet = new BottomSheet(sheetEl, { snaps, snap: this.prefs.snap, key: 'i', label: 'Receiver panel' });
    // (ham:change bubbles: only the sheet's own, not the tabs' or the widgets' inside it)
    this.offs.push(this.sheet.on('change', (e) => {
      if (e.target !== sheetEl || !e.detail?.snap) return;
      this.prefs.snap = e.detail.snap; this.savePrefs(); this.mountTab();
    }));
    const tabIndex = Math.max(0, TABS.findIndex(([k]) => k === this.prefs.tab));
    this.tabs = new Tabs(tabBar, { index: tabIndex });
    this.offs.push(this.tabs.on('change', (e) => {
      if (e.target !== tabBar) return;
      this.prefs.tab = e.detail.tab.dataset.tab; this.savePrefs(); this.mountTab();
    }));

    // ------------------------------------------------------------ state
    this.offs.push(
      store.watch(['slot'], () => this.onSlot()),
      store.watch(['rx0', 'rx1', 'info'], () => { this.applyStage(); this.updateButtons(); }),
      store.watch([`status0`, `status1`, 'rx0', 'rx1'], () => this.updatePeek()),
      store.watch(['spectrumCfg'], () => this.tabWidgets.forEach((w) => w.refresh())),
    );
    this.slotWant = null;
    this.wantStatus();

    // ------------------------------------------------------------ keys, idle, full screen
    this.onKey = (e) => {
      const a = theatreKey(e);
      if (!a) return;
      e.preventDefault();
      if (a.act === 'leave') this.leave();
      else if (a.act === 'fullscreen') this.toggleFullscreen();
      else if (a.act === 'pick') { this.soundGesture(); this.pick(a.slot); }
    };
    document.addEventListener('keydown', this.onKey);
    this.onActivity = () => this.wake();
    for (const t of ['pointermove', 'pointerdown', 'keydown', 'focusin']) this.root.addEventListener(t, this.onActivity, { passive: true });
    this.onFs = () => this.syncFullscreen();
    document.addEventListener('fullscreenchange', this.onFs);
    document.addEventListener('webkitfullscreenchange', this.onFs);
    this.syncFullscreen();
    this.wake();

    this.applyStage();
    this.updateButtons();
    this.updatePeek();
    this.mountTab();
    this.root.tabIndex = -1;
    this.root.focus({ preventScroll: true });
  }

  /** Close (from the app: no onLeave). */
  close() {
    if (!this.root) return;
    document.removeEventListener('keydown', this.onKey);
    document.removeEventListener('fullscreenchange', this.onFs);
    document.removeEventListener('webkitfullscreenchange', this.onFs);
    clearTimeout(this.idleTimer);
    const d = document;
    if (d.fullscreenElement && this.root.contains(d.fullscreenElement)) (d.exitFullscreen || d.webkitExitFullscreen)?.call(d)?.catch?.(() => {});
    this.unmountTab();
    for (const v of this.videos.values()) v.destroy();
    this.videos.clear();
    this.offs.forEach((f) => f());
    this.offs = [];
    this.slotWant?.();
    this.peek.lock.destroy();
    this.sheet.destroy();
    this.tabs.destroy();
    this.stage.destroy();
    this.root.remove();
    this.root = null;
    document.documentElement.classList.remove('ps-theatre-on');
  }

  leave() {
    this.close();
    this.onLeave();
  }

  savePrefs() { savePrefs(this.prefs); }

  // -------------------------------------------------------------- slots

  /** The RX switch (button, 0 / 1 keys): select; again: close that picture; closed: show it. */
  pick(i) {
    const sl = this.store.state[`rx${i}`];
    if (sl && !sl.available) return;
    this.stage.pick(i, { source: 'user' });
  }

  /** After the user picked or clicked a picture: remember closed / opened pictures, select the slot. */
  fromStage() {
    const running = runningOf(this.store.state);
    this.overrides = overridesFrom(this.stage.visible, running);
    if (this.stage.selected !== this.store.state.slot) this.station.saveSettings({ slot: this.stage.selected });
    else this.applyStage();
    this.updateButtons();
  }

  onSlot() {
    this.applyStage();
    this.updateButtons();
    this.updatePeek();
    this.wantStatus();
    // the tab widgets show the selected slot: mount them again on the new one
    this.mountTab();
  }

  wantStatus() {
    const n = this.store.state.slot;
    if (this.wantedSlot === n) return;
    this.slotWant?.();
    this.slotWant = this.station.want([`rx${n}.status`]);
    this.wantedSlot = n;
  }

  /** Show the pictures the state asks for (stageVisible), select the store's slot, mount / unmount their videos. */
  applyStage() {
    const st = this.stage;
    if (!st) return;
    const slot = this.store.state.slot;
    const vis = stageVisible({ running: runningOf(this.store.state), overrides: this.overrides, slot });
    vis.forEach((v, i) => { if (v && !st.visible[i]) st.show(i, true, { source: 'sync' }); });
    st.select(slot, { source: 'sync' });
    vis.forEach((v, i) => { if (!v && st.visible[i]) st.show(i, false, { source: 'sync' }); });
    this.root.dataset.pictures = st.count;
    for (let i = 0; i < SLOTS; i++) {
      const shown = st.visible[i], v = this.videos.get(i);
      if (shown && !v) this.mountVideo(i);
      else if (!shown && v) { v.destroy(); this.videos.delete(i); this.autoMuted.delete(i); }
    }
    this.applySound();
  }

  mountVideo(i) {
    const frame = this.stage.frames[i];
    const v = mountSlotVideo(frame, { store: this.store, n: i, bufferMode: this.prefs.bufferMode, audioTarget: this.prefs.audioTarget,
      statsPosition: 'bottom-right', onUpdate: () => { if (i === this.store.state.slot) this.renderPlayback(); } });
    // a double click / tap on the picture is VideoPanel's own full screen of that picture
    this.videos.set(i, v);
    if (i !== this.store.state.slot) { v.vp.setMuted(true); this.autoMuted.add(i); }
  }

  /** The selected slot has the sound, the others are muted (and get their sound back when selected). */
  applySound() {
    const sel = this.store.state.slot;
    for (const [i, v] of this.videos) {
      if (i === sel) {
        if (this.autoMuted.has(i)) { this.autoMuted.delete(i); v.vp.setMuted(false); }
      } else if (!v.vp.muted) { v.vp.setMuted(true); this.autoMuted.add(i); }
    }
  }

  /** Inside a click / key press: start the selected slot's audio (browsers allow it only from a gesture). */
  soundGesture() {
    queueMicrotask(() => {
      const v = this.videos.get(this.store.state.slot);
      if (v && !v.vp.muted && !v.player.audioEnabled) v.startSound();
    });
  }

  updateButtons() {
    if (!this.root) return;
    const st = this.store.state;
    const running = runningOf(st);
    this.rxBtns.forEach((b, i) => {
      const sl = st[`rx${i}`];
      const s = slotButton(i, { visible: this.stage.visible, selected: this.stage.selected, running,
        available: sl ? sl.available : i === 0, reason: unavailableReason(i, st.info || {}) });
      b.disabled = s.disabled;
      b.title = s.title;
      b.setAttribute('aria-label', s.title);
      b.setAttribute('aria-pressed', String(s.pressed));
      b.classList.toggle('is-closed', s.dim);
      b.classList.toggle('ps-slot-running', s.running);
    });
  }

  // -------------------------------------------------------------- full screen, idle

  toggleFullscreen() {
    const d = document;
    if (d.fullscreenElement || d.webkitFullscreenElement) (d.exitFullscreen || d.webkitExitFullscreen).call(d)?.catch?.(() => {});
    else (this.root.requestFullscreen || this.root.webkitRequestFullscreen)?.call(this.root)?.catch?.(() => {});
  }

  syncFullscreen() {
    const on = !!(document.fullscreenElement || document.webkitFullscreenElement);
    this.fsBtn.textContent = on ? 'Exit full screen' : 'Full screen';
    this.fsBtn.setAttribute('aria-pressed', String(on));
    this.fsBtn.hidden = !(this.root.requestFullscreen || this.root.webkitRequestFullscreen);
  }

  /** Pointer or key activity: show the top bar and the picture titles again; they fade after 3 s. */
  wake() {
    if (!this.root) return;
    this.root.classList.remove('is-idle');
    clearTimeout(this.idleTimer);
    this.idleTimer = setTimeout(() => this.root?.classList.add('is-idle'), IDLE_MS);
  }

  // -------------------------------------------------------------- peek line

  buildPeek() {
    const badge = el('span', { class: 'ham-badge', text: '—' });
    const slotEl = el('span', { class: 'ps-th-peek-slot ham-mono' });
    const lockEl = el('div', { class: 'ps-th-lock' });
    const lock = new LockStatus(lockEl, { steps: ['Search', 'Sync', 'Decode', 'TS'], label: 'Lock' });
    const mer = el('span', { class: 'ps-th-mer ham-mono' });
    const qef = el('span', { class: 'ps-th-qef ham-mono ham-faint' });
    const items = el('dl', { class: 'ps-th-items' });
    const scan = el('div', { class: 'ps-th-scan ps-scan ham-text-sm', 'aria-live': 'polite' });
    const root = el('div', { class: 'ps-th-peek' }, [
      el('div', { class: 'ps-th-peek-row' }, [slotEl, badge, lockEl, el('span', { class: 'ps-th-merbox' }, [mer, qef])]),
      items, scan,
    ]);
    return { root, badge, slotEl, lock, mer, qef, items, scan };
  }

  updatePeek() {
    if (!this.root) return;
    const st = this.store.state, n = st.slot;
    const s = st[`status${n}`];
    const m = s?.modcod ? dvbs2.getModcod(modcodLabel(s.modcod)) : null;
    const p = peekLine(s, { slot: st[`rx${n}`], qef: m?.esn0 ?? null });
    const k = this.peek;
    k.slotEl.textContent = `RX ${n}`;
    k.badge.textContent = p.badge[0];
    k.badge.className = `ham-badge${p.badge[1] ? ` ham-badge-${p.badge[1]}` : ''}`;
    k.lock.set(p.stage);
    k.mer.textContent = p.mer ? p.mer.text : 'MER —';
    k.mer.dataset.tone = p.mer?.tone ?? '';
    k.qef.textContent = p.mer?.qef ?? '';
    k.scan.textContent = p.scan ?? '';
    k.scan.hidden = !p.scan;
    k.scan.dataset.tone = s?.state === 'error' ? 'tx' : s?.state === 'searching_modcod' ? 'warn' : '';
    k.items.hidden = !p.items.length;
    const key = p.items.map((i) => i[0]).join();
    if (k.items.dataset.keys !== key) {
      k.items.dataset.keys = key;
      k.items.replaceChildren(...p.items.flatMap(([id, label]) => [el('dt', { text: label }), el('dd', { 'data-item': id })]));
    }
    for (const [id, , value] of p.items) {
      const dd = k.items.querySelector(`[data-item="${id}"]`);
      if (dd.textContent !== value) dd.textContent = value;
    }
  }

  // -------------------------------------------------------------- tabs

  unmountTab() {
    this.tabWidgets.forEach((w) => w.destroy());
    this.tabWidgets = [];
    this.playbackHost = null;
    for (const p of Object.values(this.panels)) p.replaceChildren();
  }

  /** Mount the open tab's widgets (only while the sheet is open: they subscribe to streams). */
  mountTab() {
    if (!this.root) return;
    this.unmountTab();
    if (this.sheet.snap !== 'open') return;
    const tab = this.prefs.tab;
    const panel = this.panels[tab];
    this.root.dataset.tab = tab;
    const box = (cls) => el('div', { class: `ps-th-widget ${cls}` });
    const add = (type, size, b) => {
      const { _height, ...saved } = this.widgetPrefs[type] ?? dashboardOptions(type);
      this.tabWidgets.push(hostWidget(type, b, this.store, { size, saved, onSaved: (s) => {
        this.widgetPrefs[type] = s;
        try { localStorage.setItem(WIDGET_PREFS_KEY, JSON.stringify(this.widgetPrefs)); } catch { /* */ }
      } }));
    };
    if (tab === 'receiver') {
      const a = box('ps-th-w-status'), b = box('ps-th-w-const');
      panel.append(el('div', { class: 'ps-th-grid ps-th-grid-rx' }, [a, b]));
      add('datv-status', 'L', a);
      add('datv-constellation', 'M', b);
    } else if (tab === 'settings') {
      const a = box('ps-th-w-control');
      panel.append(el('div', { class: 'ps-th-grid ps-th-grid-settings' }, [a, this.bufferForm()]));
      add('datv-control', 'L', a);
    } else if (tab === 'spectrum') {
      const a = box('ps-th-w-spectrum');
      panel.append(a);
      add('datv-spectrum', 'L', a);
    } else if (tab === 'playback') {
      this.playbackHost = el('div');
      this.playbackKeys = null;
      panel.append(el('div', { class: 'ps-th-widget ps-th-w-playback' }, [el('div', { class: 'ps-th-whead' }, [el('h4', { text: `Playback · RX ${this.store.state.slot}` })]), this.playbackHost]));
      this.renderPlayback();
    } else if (tab === 'events') {
      const a = box('ps-th-w-events');
      panel.append(a);
      add('events', 'M', a);
    }
  }

  /** The Automatic / Custom playback buffer of the theatre's pictures (kept with the theatre's settings). */
  bufferForm() {
    const mode = el('select', { class: 'ham-select', 'aria-label': 'Buffering' }, [['auto', 'Automatic'], ['custom', 'Custom']].map(([v, t]) => el('option', { value: v, text: t })));
    mode.value = this.prefs.bufferMode;
    const target = el('input', { class: 'ham-input ham-mono', type: 'number', min: 40, max: 3000, step: 10, value: String(this.prefs.audioTarget), 'aria-label': 'Playback buffer' });
    const sync = () => { target.disabled = mode.value !== 'custom'; };
    const apply = () => {
      const t = Math.max(40, Math.min(3000, Math.round(+target.value || 120)));
      target.value = String(t);
      this.prefs.bufferMode = mode.value;
      this.prefs.audioTarget = t;
      this.savePrefs();
      for (const v of this.videos.values()) v.setBuffer(mode.value, t);
      sync();
    };
    mode.addEventListener('change', apply);
    target.addEventListener('change', apply);
    sync();
    return el('div', { class: 'ps-th-widget ps-th-buffer' }, [
      el('div', { class: 'ps-th-whead' }, [el('h4', { text: 'Playback buffer' })]),
      el('div', { class: 'ham-field' }, [el('label', { text: 'Buffering' }), mode]),
      el('div', { class: 'ham-field' }, [el('label', { text: 'Playback buffer (ms)' }), target,
        el('div', { class: 'ham-field-help', text: 'Used in Custom mode. Automatic keeps the jitter-adaptive buffer. The current buffer is shown in the picture title.' })]),
    ]);
  }

  /** The selected picture's statistics rows (Playback tab), refreshed with the picture (every 0.5 s). */
  renderPlayback() {
    const host = this.playbackHost;
    if (!host) return;
    const v = this.videos.get(this.store.state.slot);
    const rows = v ? v.rows() : [];
    if (!rows.length) { host.replaceChildren(el('p', { class: 'ham-faint', text: 'No picture of this slot is shown.' })); this.playbackKeys = ''; return; }
    const keys = rows.map((r) => r[0]).join('|');
    if (this.playbackKeys !== keys) {
      this.playbackKeys = keys;
      this.playbackCells = kvGrid(rows.map(([label]) => [label, label]), 'ps-kv-small ps-th-playback');
      host.replaceChildren(this.playbackCells.root);
    }
    for (const [label, value, tone] of rows) this.playbackCells.set(label, value, tone);
  }
}
