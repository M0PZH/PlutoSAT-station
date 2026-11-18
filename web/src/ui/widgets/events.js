// Event log from the daemon (lock found, errors...), newest first. A view
// scrolled down stays on the rows it shows while new events arrive on top
// (keepScroll: each row has a key, stable as rows are added).
import { keepScroll } from 'hamui-dashboard';
import { el } from '../util.js';

export default {
  type: 'events',
  title: 'Events',
  description: 'What the station reports: locks, MODCOD found, errors.',
  sizes: ['S', 'M', 'L'],
  size: 'M',
  mount(ctx) {
    const { store } = ctx;
    const list = el('ol', { class: 'ps-events', 'aria-live': 'polite' });
    ctx.el.append(list);
    const release = store.station.want(['events']);
    const render = () => {
      const ev = store.state.events.slice(0, 50);
      // key: the event itself, plus its count among equal events, counted from
      // the oldest so a key does not change when newer events arrive
      const seen = new Map();
      const keys = ev.map((e) => `${e.time}|${e.source || ''}|${e.message}`).reverse()
        .map((k) => { const n = (seen.get(k) ?? 0) + 1; seen.set(k, n); return `${k}|${n}`; }).reverse();
      keepScroll(list, () => list.replaceChildren(...(ev.length ? ev.map((e, i) => el('li', { 'data-level': e.level, 'data-key': keys[i] }, [
        el('time', { text: new Date(e.time * 1000).toLocaleTimeString([], { hour12: false }) }),
        el('span', { class: 'ps-ev-src', text: e.source || '' }),
        el('span', { text: e.message }),
      ])) : [el('li', { class: 'ps-empty', text: 'No events yet' })])));
      ctx.setStatus(ev.length ? `${store.state.events.length}` : '');
    };
    const off = store.watch(['events'], render);
    render();
    return () => { off(); release(); };
  },
};
