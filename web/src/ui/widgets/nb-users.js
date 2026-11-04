// Who listens where: the narrowband channel table (GET /api/nb, polled every
// 2 s): one row per user receiver, free channels and background decoders.
// Clicking another user's row tunes this receiver to their frequency.
import { formatMHz } from '../../freq.js';
import { modeLabel } from '../../nb/tuning.js';
import { el } from '../util.js';
import { channelRows } from './nb-common.js';

export default {
  type: 'nb-users',
  title: 'Receivers',
  description: 'The station\'s narrowband receivers: who listens where, free channels.',
  sizes: ['S', 'M', 'L'],
  size: 'M',
  mount(ctx) {
    const { store, setStatus } = ctx;
    const nb = store.station.nb;
    const list = el('table', { class: 'ps-nb-users' });
    ctx.el.append(list);

    function render() {
      const s = store.state, rows = channelRows(s), lnb = s.lnbLo;
      list.replaceChildren(
        el('thead', {}, el('tr', {}, ['RX', 'Who', 'Downlink', 'Mode'].map((h) => el('th', { text: h })))),
        el('tbody', {}, rows.map((r) => {
          const ss = r.session;
          const tr = el('tr', { 'data-state': r.state, class: r.mine ? 'is-mine' : '' }, [
            el('td', { class: 'ham-mono', text: String(r.channel) }),
            el('td', { text: r.who }),
            el('td', { class: 'ham-mono', text: ss ? formatMHz(ss.downlink_hz ?? ss.freq_hz + lnb, 4) : r.state === 'free' ? 'free' : '—' }),
            el('td', { class: 'ham-mono', text: ss ? `${modeLabel(ss.mode)} ${ss.mode === 'cw' ? ss.filter_hz : (ss.filter_hz / 1e3).toFixed(1) + 'k'}` : '' }),
          ]);
          if (ss && !r.mine) {
            tr.title = 'Listen here';
            tr.tabIndex = 0;
            const go = () => nb.set({ freq_hz: ss.freq_hz, mode: ss.mode, filter_hz: ss.filter_hz });
            tr.addEventListener('click', go);
            tr.addEventListener('keydown', (e) => { if (e.key === 'Enter') go(); });
          }
          return tr;
        })),
      );
      const t = s.nbTable;
      setStatus(t ? `${t.channels_free ?? '?'} of ${t.channels ?? rows.length} free` : '');
    }
    const off = store.watch(['nbTable', 'nbSession', 'client', 'lnbLo'], render);
    render();
    return () => off();
  },
};
