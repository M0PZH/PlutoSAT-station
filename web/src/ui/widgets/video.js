// DATV video and audio of the selected slot (slot-video.js: a Player drawn
// in HamUI's VideoPanel, with the mute button, volume slider and level meter).
import { mountSlotVideo } from '../slot-video.js';
import { el } from '../util.js';

export default {
  type: 'datv-video',
  title: 'Video',
  description: 'The received picture and sound, with stream and playback statistics.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  flush: true,
  freeSize: true,       // any number of columns and half-cell rows (corner drag in edit mode)
  options: [
    { key: 'bufferMode', type: 'select', label: 'Buffering', default: 'auto', choices: [
      { value: 'auto', label: 'Automatic' }, { value: 'custom', label: 'Custom' }] },
    { key: 'stats', type: 'toggle', label: 'Show statistics', default: false },
    { key: 'audioTarget', type: 'number', label: 'Playback buffer', min: 40, max: 3000, step: 10, unit: 'ms', default: 120,
      help: 'Used in Custom mode. Automatic keeps the original jitter-adaptive buffer. The current buffer is shown on the video.' },
  ],
  mount(ctx) {
    const { store, options: o } = ctx;
    const box = el('div', { class: 'ps-video' });
    ctx.el.append(box);
    // stats bottom right: at the top they cover the title row in narrow cards
    const v = mountSlotVideo(box, { store, n: store.state.slot, bufferMode: o.bufferMode, audioTarget: o.audioTarget,
      stats: o.stats, statsPosition: 'bottom-right', onStatus: (t) => ctx.setStatus(t) });
    return {
      update(nopt) {
        v.showStats(nopt.stats);
        v.setBuffer(nopt.bufferMode, nopt.audioTarget);
      },
      resize: () => true,
      destroy: () => v.destroy(),
    };
  },
};
