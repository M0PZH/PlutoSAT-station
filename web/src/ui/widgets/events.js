// Event log from the daemon (lock found, errors...), newest first.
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
      list.replaceChildren(...(ev.length ? ev.map((e) => el('li', { 'data-level': e.level }, [
        el('time', { text: new Date(e.time * 1000).toLocaleTimeString([], { hour12: false }) }),
        el('span', { class: 'ps-ev-src', text: e.source || '' }),
        el('span', { text: e.message }),
      ])) : [el('li', { class: 'ps-empty', text: 'No events yet' })]));
      ctx.setStatus(ev.length ? `${store.state.events.length}` : '');
    };
    const off = store.watch(['events'], render);
    render();
    return () => { off(); release(); };
  },
};
