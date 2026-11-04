// VideoPanel: a canvas for decoded video with a title overlay (service,
// codec, resolution), a centred message (waiting, unsupported...), a control
// bar and a stats overlay. Generic: it knows nothing about DATV or the
// decoder; whoever owns it draws into `canvas` and calls the setters.
// Written in HamUI's style (ham-* tokens, plain class, no dependencies) so it
// can move into HamUI later.
//
//   const vp = new VideoPanel(el, { label: 'Video' });
//   player.attach(vp.canvas);
//   vp.setTitle('M0XYZ', 'H.265 · 1280×720');
//   vp.setMessage('Waiting for a key frame');      // null hides it
//   vp.setStats([['Video', '312 kbit/s'], ...]);
//   vp.addButton({ label: 'Sound on', onclick });  vp.on('fullscreen', ...)

const h = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};

export class VideoPanel {
  constructor(el, { label = 'Video', fullscreen = true } = {}) {
    this.el = el;
    el.classList.add('ham-video');
    el.setAttribute('role', 'region');
    el.setAttribute('aria-label', label);
    this.stage = h('div', 'ham-video-stage');
    this.canvas = h('canvas', 'ham-video-canvas');
    this.canvas.width = 640; this.canvas.height = 360;
    this.canvas.setAttribute('aria-label', label);
    this.titleEl = h('div', 'ham-video-title');
    this.titleMain = h('b');
    this.titleSub = h('span');
    this.titleEl.append(this.titleMain, this.titleSub);
    this.msgEl = h('div', 'ham-video-msg');
    this.msgEl.hidden = true;
    this.statsEl = h('dl', 'ham-video-stats');
    this.statsEl.hidden = true;
    this.stage.append(this.canvas, this.titleEl, this.msgEl, this.statsEl);
    this.bar = h('div', 'ham-video-bar');
    this.barLeft = h('div', 'ham-video-bar-group');
    this.barRight = h('div', 'ham-video-bar-group');
    this.bar.append(this.barLeft, h('span', 'ham-spacer'), this.barRight);
    el.append(this.stage, this.bar);
    this._statCells = new Map();
    this.statsBtn = this.addButton({ label: 'Stats', title: 'Show playback statistics', side: 'right', onclick: () => this.showStats(this.statsEl.hidden) });
    this.statsBtn.setAttribute('aria-pressed', 'false');
    if (fullscreen && (el.requestFullscreen || el.webkitRequestFullscreen)) {
      this.addButton({ label: 'Full screen', side: 'right', onclick: () => this.toggleFullscreen() });
    }
    this.stage.addEventListener('dblclick', () => this.toggleFullscreen());
  }

  /** Add a small button to the control bar; returns it. */
  addButton({ label, title, onclick, side = 'left', cls = '' }) {
    const b = h('button', `ham-btn ham-btn-sm ham-btn-ghost ${cls}`, label);
    b.type = 'button';
    if (title) b.title = title;
    if (onclick) b.addEventListener('click', onclick);
    (side === 'right' ? this.barRight : this.barLeft).append(b);
    return b;
  }

  /** Add any element (e.g. a volume slider) to the control bar. */
  addControl(node, side = 'left') { (side === 'right' ? this.barRight : this.barLeft).append(node); return node; }

  setTitle(main, sub = '') {
    if (this.titleMain.textContent !== (main || '')) this.titleMain.textContent = main || '';
    if (this.titleSub.textContent !== (sub || '')) this.titleSub.textContent = sub || '';
    this.titleEl.hidden = !main && !sub;
  }

  /** Centred message over the picture; tone 'warn' | 'error' | ''; null hides it. */
  setMessage(text, tone = '') {
    this.msgEl.hidden = !text;
    if (text && this.msgEl.textContent !== text) this.msgEl.textContent = text;
    this.msgEl.dataset.tone = tone;
  }

  /** Stats overlay rows: [[label, value, tone?], ...]. */
  setStats(rows) {
    if (this.statsEl.hidden) { this._pending = rows; return; }
    const seen = new Set();
    for (const [label, value, tone] of rows) {
      seen.add(label);
      let c = this._statCells.get(label);
      if (!c) {
        const dt = h('dt', '', label), dd = h('dd');
        this.statsEl.append(dt, dd);
        c = { dt, dd };
        this._statCells.set(label, c);
      }
      const t = value == null ? '—' : String(value);
      if (c.dd.textContent !== t) c.dd.textContent = t;
      c.dd.dataset.tone = tone || '';
    }
    for (const [label, c] of this._statCells) {
      if (!seen.has(label)) { c.dt.remove(); c.dd.remove(); this._statCells.delete(label); }
    }
  }

  showStats(on) {
    this.statsEl.hidden = !on;
    this.statsBtn.setAttribute('aria-pressed', String(!!on));
    if (on && this._pending) this.setStats(this._pending);
  }

  toggleFullscreen() {
    const d = document;
    if (d.fullscreenElement || d.webkitFullscreenElement) (d.exitFullscreen || d.webkitExitFullscreen).call(d);
    else (this.el.requestFullscreen || this.el.webkitRequestFullscreen)?.call(this.el);
  }

  destroy() { this.el.replaceChildren(); this.el.classList.remove('ham-video'); }
}
