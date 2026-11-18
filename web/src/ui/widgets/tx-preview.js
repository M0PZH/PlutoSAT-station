// What is actually on air: the transport stream being sent, demultiplexed
// by the daemon (tx0.video / tx0.audio, api.md 7.6), or the own downlink on
// rx0 (in --sim and with the AD9363 loopback the receiver gets the TX
// signal), played by the same Player as the receive view. With the test
// pattern the clock code is read back from every shown frame: glass to
// screen latency.
import { VideoPanel, Segmented } from 'hamui';
import { Player } from '../../media/player.js';
import { codecName } from '../../media/codecs.js';
import { codeLayout, readCode, codeLatency, LatencyStats } from '../../tx/clockcode.js';
import { rxForTx, rxPathIsLoopback } from '../../tx/plan.js';
import { formatOffset } from '../../freq.js';
import { el, showError } from '../util.js';

export const TX_SOURCE = 128;      // the binary source byte of tx0.video / tx0.audio (0x80 + slot)

export default {
  type: 'tx-preview',
  title: 'On air',
  description: 'The transmission as sent (tx0 preview) or as received on rx0, with the measured glass-to-screen latency.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  flush: true,
  freeSize: true,       // any number of columns and half-cell rows (corner drag in edit mode)
  options: [
    { key: 'bufferMode', type: 'select', label: 'Buffering', default: 'auto', choices: [
      { value: 'auto', label: 'Automatic' }, { value: 'custom', label: 'Custom' }] },
    { key: 'audioTarget', type: 'number', label: 'Playback buffer', min: 40, max: 3000, step: 10, unit: 'ms', default: 120 },
    { key: 'stats', type: 'toggle', label: 'Show statistics', default: false },
  ],
  mount(ctx) {
    const { store, options: o } = ctx;
    const station = store.station;
    const tx = station.tx;
    const wrap = el('div', { class: 'ps-tx-prev' });
    const bar = el('div', { class: 'ps-tx-prev-bar' });
    const segEl = el('div', { class: 'ham-seg ham-seg-sm' });
    const seg = new Segmented(segEl, { label: 'Preview source', items: [{ value: 'tx0', label: 'Sent (tx0)' }, { value: 'rx0', label: 'Downlink (rx0)' }], value: tx.prefs.preview === 'rx0' ? 'rx0' : 'tx0' });
    const tune = el('button', { class: 'ham-btn ham-btn-sm ham-btn-ghost', type: 'button', text: 'Tune rx0 to TX' });
    // where rx0 finds the own signal: Auto follows the daemon's report of the AD9363 loopback
    const path = el('select', { class: 'ham-select ham-input-sm ps-tx-path', name: 'rxpath', 'aria-label': 'Downlink path for rx0' }, [
      ['auto', 'Auto'], ['loopback', 'Loopback'], ['cable', 'Cable (RF)'], ['qo100', 'Via QO-100']].map(([v, t]) => el('option', { value: v, text: t })));
    path.value = tx.prefs.rxPath ?? 'auto';
    const autoOpt = path.querySelector('option[value="auto"]');
    path.title = 'Auto: as the station reports the AD9363 loopback (digital: at the TX offset; off: the QO-100 downlink, uplink + 8089.5 MHz). Loopback / Cable (RF: TX cabled to RX, rx0 at the uplink frequency) / Via QO-100: override.';
    path.addEventListener('change', () => tx.setPrefs({ rxPath: path.value }));
    const latEl = el('span', { class: 'ps-tx-lat ham-mono', title: 'Glass to screen: the test pattern\'s clock code read back from the shown frame' });
    bar.append(segEl, tune, path, el('span', { class: 'ham-spacer' }), latEl);
    const box = el('div', { class: 'ps-video' });
    wrap.append(bar, box);
    ctx.el.append(wrap);

    const vp = new VideoPanel(box, { label: 'Transmit preview', aspect: 'fill', statsPosition: 'bottom-right' });
    vp.showStats(o.stats);
    let which = seg.value;
    let player = null, release = null, offs = [];
    const stats = { tx0: new LatencyStats(), rx0: new LatencyStats() };
    let row = null;

    const read = (g, w, h) => {
      if (!tx.prefs.measure) return;
      const L = codeLayout(w, h);
      const y = Math.round(L.y + L.height / 2);
      if (y < 0 || y >= h) return;
      const d = g.getImageData(0, y, w, 1).data;
      row = d;
      const code = readCode((x) => { const i = Math.max(0, Math.min(w - 1, x)) * 4; return 0.299 * row[i] + 0.587 * row[i + 1] + 0.114 * row[i + 2]; }, w, h);
      if (code == null) { stats[which].miss(); return; }
      const ms = codeLatency(code, performance.now());
      if (ms < 60000) stats[which].add(ms);
    };

    function attach() {
      release?.(); offs.forEach((f) => f()); player?.destroy();
      const src = which === 'tx0' ? TX_SOURCE : 0;
      const mediaKey = which === 'tx0' ? 'txMedia0' : 'media0';
      player = new Player(vp.canvas, { serverClock: station.serverClock, audioTarget: o.audioTarget / 1000, bufferMode: o.bufferMode });
      player.setVolume(vp.volume, vp.muted);
      player.onDraw = read;
      release = station.want(which === 'tx0' ? ['tx0.video', 'tx0.audio'] : ['rx0.video', 'rx0.audio', 'rx0.status']);
      offs = [
        store.on('video', (f) => { if (f.source === src) player.video(f); }),
        store.on('audio', (f) => { if (f.source === src) player.audio(f); }),
        store.watch([mediaKey], () => { player.setMedia(store.state[mediaKey]); update(); }),
      ];
      if (store.state[mediaKey]) player.setMedia(store.state[mediaKey]);
      player.addEventListener('change', () => update());
      stats[which].reset();
      update();
    }

    const offVp = [
      vp.on('unmute', async () => { try { await player.enableAudio(); } catch (e) { console.warn(e); } update(); }),
      vp.on('volume', async (e) => {
        player.setVolume(e.detail.volume, e.detail.muted);
        if (!e.detail.muted && !player.audioEnabled) { try { await player.enableAudio(); } catch { /* */ } }
        update();
      }),
    ];
    seg.on('change', (e) => { which = e.detail.value; tx.setPrefs({ preview: which }); attach(); });
    tune.addEventListener('click', async () => {
      const c = store.state.tx0?.config, r = store.state.radio;
      if (!c) return;
      const hw = store.state.info?.hardware;
      const loopback = rxPathIsLoopback(path.value, { status: store.state.txStatus, radio: r, hardware: hw });
      const { loop, cable, patch } = rxForTx(c, { hardware: hw, rxLoHz: r?.rx_lo_hz ?? 0, lnbLo: store.state.lnbLo, loopback,
        cable: path.value === 'cable', txLoHz: store.state.txStatus?.radio?.tx_lo_hz ?? null });
      try {
        await station.configureSlot(0, patch, { start: true });
        if (which !== 'rx0') seg.select('rx0');
        ctx.setStatus(`rx0 at ${formatOffset(patch.offset_hz)} (${cable ? 'cable' : loop ? 'loopback' : 'via QO-100'})`);
      } catch (err) { showError(err, 'Tune rx0'); }
    });

    let wasState = null;
    function update() {
      if (!player) return;
      const s = store.state, slot = s.tx0;
      const st = player.stats();
      const state = slot?.state ?? 'off';
      if (state !== wasState) { if (state === 'on_air') { stats.tx0.reset(); stats.rx0.reset(); } wasState = state; }
      const media = which === 'tx0' ? s.txMedia0 : s.media0;
      const v = media?.video, a = media?.audio;
      vp.setTitle(which === 'tx0' ? `Sent: ${media?.service?.name ?? slot?.config?.callsign ?? 'tx0'}` : `Downlink rx0${media?.service?.name ? `: ${media.service.name}` : ''}`,
        [v ? codecName(v.codec_id) : null, st.video.width ? `${st.video.width}×${st.video.height}` : null, a ? codecName(a.codec_id) : null, `${st.buffer.mode === 'auto' ? 'Auto' : 'Custom'} buffer ${st.buffer.targetMs.toFixed(0)} ms`].filter(Boolean).join(' · '));
      let msg = null, tone = '';
      if (which === 'tx0') {
        if (!slot?.available) msg = 'No transmitter';
        else if (state !== 'on_air') msg = state === 'armed' ? 'Armed: nothing on air' : 'Not transmitting';
        else if (slot.config?.carrier_only) msg = 'Unmodulated carrier: no picture';
        else if (st.video.state === 'unsupported') { msg = st.video.message; tone = 'error'; }
        else if (st.video.state !== 'playing') msg = st.video.message || 'Waiting for the first key frame…';
      } else {
        const rs = s.status0, rx = s.rx0;
        if (!rx?.running) msg = 'rx0 stopped (Tune rx0 to TX starts it)';
        else if (!rs?.locked) msg = state === 'on_air' ? 'rx0: no lock yet' : 'rx0: no signal';
        else if (st.video.state === 'unsupported') { msg = st.video.message; tone = 'error'; }
        else if (st.video.state !== 'playing') msg = st.video.message || 'Starting video…';
      }
      vp.setMessage(msg, tone);
      const noSound = !a || st.audio.state === 'unsupported';
      vp.setAudioAvailable(!noSound, noSound ? (a ? st.audio.message : 'No audio') : '');
      vp.setSoundBlocked(!noSound && !player.audioEnabled);
      const sum = stats[which].summary();
      tx.setLatency(which === 'tx0' ? 'preview' : 'downlink', sum);
      latEl.textContent = sum ? `glass → screen ${sum.median} ms (p90 ${sum.p90})` : tx.prefs.video === 'pattern' ? '' : 'latency: use the test pattern';
      tune.disabled = s.role !== 'admin' || !slot?.config;
      const auto = rxPathIsLoopback('auto', { status: s.txStatus, radio: s.radio, hardware: s.info?.hardware }) ? 'loopback' : 'QO-100';
      if (autoOpt.textContent !== `Auto (${auto})`) autoOpt.textContent = `Auto (${auto})`;
      vp.setStats([
        ['Video', `${st.video.codec ?? '—'} · ${(st.video.bitrate / 1e3).toFixed(0)} kbit/s · ${st.video.fps.toFixed(1)} fps`],
        ['Frames', `shown ${st.video.shown} · late ${st.video.late} · skipped ${st.video.skipped}`],
        ['Audio', a ? `${st.audio.codec ?? codecName(a.codec_id)} · ${(st.audio.bitrate / 1e3).toFixed(0)} kbit/s` : 'none'],
        ['Net → screen', st.latency.video == null ? '—' : `${st.latency.video.toFixed(0)} ms`],
        ['Glass → screen', sum ? `median ${sum.median} · min ${sum.min} · max ${sum.max} ms · read ${sum.count} / missed ${sum.misses}` : '—'],
        ['Timelines', `${st.sync.timelines} · discontinuities ${st.video.discontinuities}`],
      ]);
      ctx.setStatus(state === 'on_air' ? 'ON AIR' : '');
    }
    attach();
    const timer = setInterval(update, 500);
    const offS = store.watch(['tx0', 'status0', 'rx0', 'radio'], () => update());
    const levelTimer = setInterval(() => vp.setLevel(player?.level() ?? 0), 50);
    return {
      update(n) { o.audioTarget = n.audioTarget; o.bufferMode = n.bufferMode; vp.showStats(n.stats); player?.setBuffer(n.bufferMode, n.audioTarget / 1000); },
      resize: () => true,
      destroy() {
        clearInterval(timer); clearInterval(levelTimer); offS();
        release?.(); offs.forEach((f) => f()); offVp.forEach((f) => f());
        player?.destroy(); vp.destroy(); seg.destroy();
      },
    };
  },
};
