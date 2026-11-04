// DATV video and audio of the selected slot: one Player (WebCodecs + the
// AudioWorklet clock) per slot, drawn in a VideoPanel.
import { VideoPanel } from '../../components/video-panel.js';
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
    { key: 'stats', type: 'toggle', label: 'Show statistics', default: false },
    { key: 'audioTarget', type: 'range', label: 'Audio buffer', min: 40, max: 500, step: 10, unit: 'ms', default: 120,
      help: 'Smaller is lower latency; larger rides out network jitter.' },
  ],
  mount(ctx) {
    const { store, options: o } = ctx;
    const station = store.station;
    const n = store.state.slot;
    const box = el('div', { class: 'ps-video' });
    ctx.el.append(box);
    const vp = new VideoPanel(box, { label: `Video, receive slot ${n}` });
    const player = new Player(vp.canvas, { serverClock: station.serverClock, audioTarget: o.audioTarget / 1000 });
    vp.showStats(o.stats);
    station.players.set(n, player);      // for the console and the e2e test

    const sound = vp.addButton({ label: 'Sound on', cls: 'ps-sound', onclick: async () => {
      try {
        if (!player.audioCtx) await player.enableAudio();
        else if (player.audioCtx.state === 'running') await player.audioCtx.suspend();
        else await player.audioCtx.resume();
      } catch (err) { console.warn(err); }
      update();
    } });
    const vol = el('input', { type: 'range', class: 'ham-range ps-volume', min: 0, max: 1, step: 0.05, value: 1, 'aria-label': 'Volume' });
    vol.addEventListener('input', () => player.setVolume(+vol.value));
    vp.addControl(vol);

    const release = station.want([`rx${n}.video`, `rx${n}.audio`]);
    const offs = [
      store.on('video', (f) => { if (f.source === n) player.video(f); }),
      store.on('audio', (f) => { if (f.source === n) player.audio(f); }),
      store.watch([`media${n}`], () => { player.setMedia(store.state[`media${n}`]); update(); }),
      store.watch([`rx${n}`, `status${n}`], () => update()),
    ];
    if (store.state[`media${n}`]) player.setMedia(store.state[`media${n}`]);
    let wasRunning = !!store.state[`rx${n}`]?.running;

    function update() {
      const s = store.state[`rx${n}`], status = store.state[`status${n}`], media = store.state[`media${n}`];
      const st = player.stats();
      const running = !!s?.running;
      if (wasRunning && !running) player.reset();
      wasRunning = running;
      const svc = media?.service?.name || status?.service?.name || '';
      const v = media?.video, a = media?.audio;
      const sub = [v ? codecName(v.codec_id) : null, st.video.width ? `${st.video.width}×${st.video.height}` : null,
        a ? codecName(a.codec_id) : null].filter(Boolean).join(' · ');
      vp.setTitle(svc, sub);

      let msg = null, tone = '';
      if (s && !s.available) { msg = `Receive slot ${n} is not available in this bitstream`; tone = 'warn'; }
      else if (!running) msg = 'Receiver stopped';
      else if (!status?.locked) msg = status?.state === 'searching_modcod' ? 'Searching…' : 'No signal';
      else if (!media || media.program == null) msg = 'Waiting for the programme (PAT / PMT)…';
      else if (st.video.state === 'unsupported') { msg = st.video.message; tone = 'error'; }
      else if (st.video.state !== 'playing') msg = st.video.message || (v ? 'Starting video…' : 'No video in this service');
      vp.setMessage(msg, tone);

      // sound button / audio notice
      const aState = st.audio.state;
      sound.disabled = !a || aState === 'unsupported';
      sound.textContent = !a ? 'No audio' : aState === 'unsupported' ? 'Audio n/a' : player.audioEnabled ? 'Mute' : 'Sound on';
      sound.title = aState === 'unsupported' ? st.audio.message : '';
      sound.setAttribute('aria-pressed', String(player.audioEnabled));
      vol.hidden = !player.audioEnabled;
      ctx.setStatus(aState === 'unsupported' && a ? st.audio.message : st.video.fps ? `${st.video.fps.toFixed(0)} fps` : '');

      const pong = station.socket.pong?.queue;
      const lat = st.latency;
      vp.setStats([
        ['Video', `${st.video.codec ?? '—'} · ${formatBitrate(st.video.bitrate)}`],
        ['Frames', `${st.video.fps.toFixed(1)} fps · shown ${st.video.shown} · late ${st.video.late} · skipped ${st.video.skipped}`, st.video.late + st.video.skipped > 0 ? 'warn' : ''],
        ['Audio', a ? `${st.audio.codec ?? codecName(a.codec_id)} · ${formatBitrate(st.audio.bitrate)}${aState === 'unsupported' ? ' · not supported' : st.audio.enabled ? '' : ' · muted'}` : 'none', aState === 'unsupported' ? 'warn' : ''],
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
        player.setAudioTarget(nopt.audioTarget / 1000);
      },
      resize: () => true,
      destroy() {
        clearInterval(timer);
        offs.forEach((f) => f());
        release();
        if (station.players.get(n) === player) station.players.delete(n);
        player.destroy();
        vp.destroy();
      },
    };
  },
};
