// The picture and sound of one receive slot: a Player (WebCodecs, with
// hamui/media's AudioStreamPlayer as the clock) drawn in HamUI's VideoPanel
// (mute button, volume slider, level meter). Used by the datv-video widget
// (the selected slot) and by the theatre page (one per shown slot).
import { VideoPanel } from 'hamui';
import { Player } from '../media/player.js';
import { codecName } from '../media/codecs.js';
import { formatBitrate } from '../freq.js';

const ms = (v) => (v == null || !Number.isFinite(v) ? '—' : `${v.toFixed(0)} ms`);

/**
 * Mount slot `n`'s video into `host`. Returns {vp, player, update(), rows(),
 * setBuffer(mode, ms), showStats(on), startSound(), destroy()}.
 * `onStatus(text)` gets a short status (fps, or why the sound is missing).
 */
export function mountSlotVideo(host, { store, n, bufferMode = 'auto', audioTarget = 120, stats = false,
  statsPosition = 'bottom-right', onStatus = () => {}, onUpdate = () => {} }) {
  const station = store.station;
  const vp = new VideoPanel(host, { label: `Video, receive slot ${n}`, aspect: 'fill', statsPosition });
  const player = new Player(vp.canvas, { serverClock: station.serverClock, audioTarget: audioTarget / 1000, bufferMode });
  vp.showStats(stats);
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
  let rows = [];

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
    onStatus(aState === 'unsupported' && a ? st.audio.message : st.video.fps ? `${st.video.fps.toFixed(0)} fps` : '');

    const pong = station.socket.pong?.queue;
    const lat = st.latency;
    rows = [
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
    ];
    vp.setStats(rows);
    onUpdate();
  }
  const timer = setInterval(update, 500);
  const onChange = () => update();
  player.addEventListener('change', onChange);
  update();

  return {
    vp, player, update, startSound,
    /** The statistics rows of the last update: [[label, value, tone?], …]. */
    rows: () => rows,
    showStats: (on) => vp.showStats(on),
    setBuffer: (mode, targetMs) => { player.setBuffer(mode, targetMs / 1000); update(); },
    destroy() {
      clearInterval(timer);
      clearInterval(levelTimer);
      player.removeEventListener('change', onChange);
      offs.forEach((f) => f());
      offVp.forEach((f) => f());
      release();
      if (station.players.get(n) === player) station.players.delete(n);
      player.destroy();
      vp.destroy();
    },
  };
}
