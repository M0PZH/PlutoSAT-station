// Constellation of the selected slot: 1024 symbols at ~5 Hz into HamUI's
// density plot with fading persistence.
import { Constellation, dvbs2 } from 'hamui';
import { modcodLabel } from '../../freq.js';
import { el } from '../util.js';

export default {
  type: 'datv-constellation',
  title: 'Constellation',
  description: 'I/Q symbols of the selected slot with fading persistence.',
  sizes: ['S', 'M', 'L'],
  size: 'S',
  flush: true,
  options: [
    { key: 'persistence', type: 'segmented', label: 'Persistence', default: 0.82, choices: [
      { value: 0.5, label: 'Short' }, { value: 0.82, label: 'Medium' }, { value: 0.95, label: 'Long' }] },
    { key: 'ideal', type: 'toggle', label: 'Ideal points', default: true },
  ],
  mount(ctx) {
    const { store, options: o } = ctx;
    const n = store.state.slot;
    const box = el('div', { class: 'ps-const' });
    const plot = el('div');
    box.append(plot);
    ctx.el.append(box);
    const c = new Constellation(plot, { persistence: o.persistence, showIdeal: o.ideal, showMer: false, label: `Constellation, slot ${n}` });
    let mod = null, lastAt = 0;
    const offFrames = store.on('constellation', (f) => {
      if (f.source !== n) return;
      lastAt = performance.now();
      c.push(f.iq);
      ctx.setStatus(f.timingLoop ? 'before carrier recovery' : '');
    });
    const offStatus = store.watch([`status${n}`], () => {
      const s = store.state[`status${n}`];
      const m = s?.modcod ? dvbs2.getModcod(modcodLabel(s.modcod)) : null;
      const key = m ? m.name : null;
      if (key !== mod) { mod = key; c.setModulation(m ? m.modulation : 'QPSK', m?.rate); }
    });
    // no frames for a while (slot stopped): clear the old picture
    const fade = setInterval(() => { if (lastAt && performance.now() - lastAt > 3000) { c.clear(); lastAt = 0; } }, 1000);
    const release = store.station.want([`rx${n}.constellation`, `rx${n}.status`]);
    return {
      update(no) { c.options.persistence = +no.persistence; c.options.showIdeal = no.ideal; c.clear(); },
      resize: () => true,
      destroy() { offFrames(); offStatus(); clearInterval(fade); release(); c.destroy(); },
    };
  },
};
