// DATV video and audio of the selected slot: one Player (WebCodecs, with
// hamui/media's AudioStreamPlayer as the clock) per slot, drawn in HamUI's
// VideoPanel (which brings the mute button, volume slider and level meter).
import { VideoPanel } from 'hamui';
import { Player } from '../../media/player.js';
import { codecName } from '../../media/codecs.js';
import { formatBitrate } from '../../freq.js';
import { el } from '../util.js';

const ms = (v) => (v == null || !Number.isFinite(v) ? '—' : `${v.toFixed(0)} ms`);

export default {
  type: 'datv-video',
  title: 'Video',
  description: 'The received picture and sound, with stream and playback statistics.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  flush: true,
  options: [
    { key: 'bufferMode', type: 'select', label: 'Buffering', default: 'auto', choices: [
      { value: 'auto', label: 'Automatic' }, { value: 'custom', label: 'Custom' }] },
    { key: 'stats', type: 'toggle', label: 'Show statistics', default: false },
    { key: 'audioTarget', type: 'number', label: 'Playback buffer', min: 40, max: 3000, step: 10, unit: 'ms', default: 120,
      help: 'Used in Custom mode. Automatic keeps the original jitter-adaptive buffer. The current buffer is shown on the video.' },
  ],
  mount(ctx) {
    const { store, options: o } = ctx;
    const station = store.station;
    const n = store.state.slot;
    const box = el('div', { class: 'ps-video' });
    ctx.el.append(box);
    // stats bottom right: at the top they cover the title row in narrow cards
    const vp = new VideoPanel(box, { label: `Video, receive slot ${n}`, aspect: 'fill', statsPosition: 'bottom-right' });
    const player = new Player(vp.canvas, { serverClock: station.serverClock, audioTarget: o.audioTarget / 1000, bufferMode: o.bufferMode });
    vp.showStats(o.stats);
    station.players.set(n, player);      // for the console and the e2e test

    // Sound. Browsers start audio only from a click or tap: until then the
    // panel shows its "Turn sound on" chip. Unmuting from the control bar (a
    // click, the slider, the M key) starts it too. Muting only sets the gain
    // to 0: the audio keeps running as the A/V clock.
    const hasSound = () => !!store.state[`media${n}`]?.audio && player.aState !== 'unsupported';
    const startSound = async () => {
      try { await player.enableAudio(); } catch (err) { console.warn(err); }
      update();
    };
    player.setVolume(vp.volume, vp.muted);
    const offVp = [
      vp.on('unmute', () => startSound()),
      vp.on('volume', (e) => {
        player.setVolume(e.detail.volume, e.detail.muted);
        if (!e.detail.muted && !player.audioEnabled && hasSound()) startSound();
        update();
      }),
    ];
    const levelTimer = setInterval(() => vp.setLevel(player.level()), 50);

    const release = station.want([`rx${n}.video`, `rx${n}.audio`]);
    const offs = [
      store.on('video', (f) => { if (f.source === n) player.video(f); }),
      store.on('audio', (f) => { if (f.source === n) player.audio(f); }),
      store.watch([`media${n}`], () => { player.setMedia(store.state[`media${n}`]); update(); }),
      store.watch([`rx${n}`, `status${n}`], () => update()),
    ];
    if (store.state[`media${n}`]) player.setMedia(store.state[`media${n}`]);
    let wasRunning = !!store.state[`rx${n}`]?.running;
    let audioWhy = null;                 // what setAudioAvailable() was last given

    function update() {
      const s = store.state[`rx${n}`], status = store.state[`status${n}`], media = store.state[`media${n}`];
      const st = player.stats();
      const running = !!s?.running;
      if (wasRunning && !running) player.reset();
      wasRunning = running;
      const svc = media?.service?.name || status?.service?.name || '';
      const v = media?.video, a = media?.audio;
      const sub = [v ? codecName(v.codec_id) : null, st.video.width ? `${st.video.width}×${st.video.height}` : null,
        a ? codecName(a.codec_id) : null, `${st.buffer.mode === 'auto' ? 'Auto' : 'Custom'} buffer ${st.buffer.targetMs.toFixed(0)} ms`].filter(Boolean).join(' · ');
      vp.setTitle(svc, sub);

      let msg = null, tone = '';
      if (s && !s.available) { msg = `Receive slot ${n} is not available in this bitstream`; tone = 'warn'; }
      else if (!running) msg = 'Receiver stopped';
      else if (!status?.locked) msg = status?.state === 'searching_modcod' ? 'Searching…' : 'No signal';
      else if (!media || media.program == null) msg = 'Waiting for the programme (PAT / PMT)…';
      else if (st.video.state === 'unsupported') { msg = st.video.message; tone = 'error'; }
      else if (st.video.state !== 'playing') msg = st.video.message || (v ? 'Starting video…' : 'No video in this service');
      vp.setMessage(msg, tone);

      // sound chip and the panel's audio controls
      const aState = st.audio.state;
      const noSound = !a || aState === 'unsupported';
      // no sound in this stream: mute and volume disabled, with the reason as their tooltip
      const why = noSound ? (a ? st.audio.message : 'No audio in this service') : '';
      if (why !== audioWhy) { vp.setAudioAvailable(!noSound, why); audioWhy = why; }
      vp.setSoundBlocked(!noSound && !player.audioEnabled);
      ctx.setStatus(aState === 'unsupported' && a ? st.audio.message : st.video.fps ? `${st.video.fps.toFixed(0)} fps` : '');

      const pong = station.socket.pong?.queue;
      const lat = st.latency;
      vp.setStats([
        ['Video', `${st.video.codec ?? '—'} · ${formatBitrate(st.video.bitrate)}`],
        ['Frames', `${st.video.fps.toFixed(1)} fps · shown ${st.video.shown} · late ${st.video.late} · skipped ${st.video.skipped}`, st.video.late + st.video.skipped > 0 ? 'warn' : ''],
        ['Audio', a ? `${st.audio.codec ?? codecName(a.codec_id)} · ${formatBitrate(st.audio.bitrate)}${aState === 'unsupported' ? ' · not supported' : !st.audio.enabled ? ' · sound off' : vp.muted ? ' · muted' : ''}` : 'none', aState === 'unsupported' ? 'warn' : ''],
        ['Audio buffer', st.audio.fill == null ? '—' : `${(st.audio.fill * 1000).toFixed(0)} / ${(st.audio.target * 1000).toFixed(0)} ms · ${st.audio.ppm >= 0 ? '+' : ''}${st.audio.ppm.toFixed(0)} ppm`],
        ['Arrival jitter', `${(st.audio.jitter * 1000).toFixed(0)} ms (buffer at least ${(st.audio.minTarget * 1000).toFixed(0)} ms)`],
        ['Underruns / drops', `${st.audio.underruns} / ${st.audio.drops}`, st.audio.underruns + st.audio.drops > 0 ? 'warn' : ''],
        ['A/V offset', st.sync.avOffsetMs == null ? '—' : `${st.sync.avOffsetMs.toFixed(0)} ms (clock: ${st.sync.clock})`],
        ['Latency', `net→screen ${ms(lat.video)} · net→speaker ${ms(lat.audio)}`],
        ['From daemon', `→screen ${ms(lat.videoServer)} · →speaker ${ms(lat.audioServer)}`],
        ['PTS − PCR', ms(lat.pcrLead)],
        ['Server drops', pong ? `video ${pong.video_dropped} · audio ${pong.audio_dropped} · gaps ${station.socket.stats.gaps}` : `gaps ${station.socket.stats.gaps}`],
        ['Timelines', `${st.sync.timelines} · discontinuities ${st.video.discontinuities} · decoder errors ${st.errors}`],
      ]);
    }
    const timer = setInterval(update, 500);
    const onChange = () => update();
    player.addEventListener('change', onChange);
    update();

    return {
      update(nopt) {
        vp.showStats(nopt.stats);
        player.setBuffer(nopt.bufferMode, nopt.audioTarget / 1000);
      },
      resize: () => true,
      destroy() {
        clearInterval(timer);
        clearInterval(levelTimer);
        offs.forEach((f) => f());
        offVp.forEach((f) => f());
        release();
        if (station.players.get(n) === player) station.players.delete(n);
        player.destroy();
        vp.destroy();
      },
    };
  },
};
