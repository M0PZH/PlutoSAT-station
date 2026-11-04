// What the transmitter sends: the picture (test pattern with the clock,
// camera, screen), the sound (test tone, microphone, silence), the codecs
// (what this browser's WebCodecs encoders support), picture size, frame
// rate, key frame interval and the video rate, with the local preview of
// the encoder's input and the sound level.
import { el, showError } from '../util.js';
import { VIDEO_SOURCES, AUDIO_SOURCES, listDevices, captureSupport } from '../../tx/capture.js';
import { RESOLUTIONS, FPS_CHOICES, VIDEO_CODECS, AUDIO_CODECS, encoderSettings } from '../../tx/plan.js';
import { formatBitrate } from '../../freq.js';

const field = (label, control, help) => el('div', { class: 'ham-field' }, [el('label', { text: label }), control, help]);
const select = (name, label, items) => el('select', { class: 'ham-select ham-input-sm', name, 'aria-label': label }, items.map(([v, t]) => el('option', { value: String(v), text: t })));

export default {
  type: 'tx-source',
  title: 'Transmit source',
  description: 'Picture and sound sources, codecs, picture size and frame rate, with the encoder input preview.',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const tx = store.station.tx;
    const root = el('div', { class: 'ps-tx-src' });
    ctx.el.append(root);

    const sup = captureSupport();
    const preview = el('div', { class: 'ps-tx-local' });
    preview.append(tx.vcap.canvas);
    tx.vcap.canvas.classList.add('ps-tx-local-canvas');
    const idle = el('div', { class: 'ps-tx-local-idle', text: 'Source off' });
    preview.append(idle);
    const level = el('div', { class: 'ps-tx-level', role: 'meter', 'aria-label': 'Sound level', 'aria-valuemin': 0, 'aria-valuemax': 1 }, [el('span')]);

    const vSrc = select('video', 'Picture source', VIDEO_SOURCES.filter(([v]) => v !== 'screen' || sup.screen));
    const cam = select('camera', 'Camera', [['', 'Default camera']]);
    const aSrc = select('audio', 'Sound source', AUDIO_SOURCES);
    const mic = select('mic', 'Microphone', [['', 'Default microphone']]);
    const vcodec = select('vcodec', 'Video codec', VIDEO_CODECS);
    const acodec = select('acodec', 'Audio codec', AUDIO_CODECS);
    const chans = select('channels', 'Channels', [[1, 'Mono'], [2, 'Stereo']]);
    const res = select('resolution', 'Picture size', [['auto', 'Auto'], ...RESOLUTIONS.map(([w, h]) => [`${w}x${h}`, `${w}×${h}`])]);
    const fps = select('fps', 'Frame rate', [['auto', 'Auto'], ...FPS_CHOICES.map((f) => [f, `${f} fps`])]);
    const keyint = select('keyint', 'Key frame interval', [['auto', 'Auto'], [0.5, '0.5 s'], [1, '1 s'], [2, '2 s'], [3, '3 s'], [4, '4 s'], [6, '6 s']]);
    const scale = select('rateScale', 'Video rate', [[1, '100 % of the target'], [0.9, '90 %'], [0.8, '80 %'], [0.7, '70 %'], [0.5, '50 %']]);
    const startBtn = el('button', { class: 'ham-btn ham-btn-sm ham-btn-primary', type: 'button', text: 'Start source' });
    const encLine = el('div', { class: 'ps-tx-encline ham-mono' });
    const note = el('p', { class: 'ham-field-error', role: 'alert' });

    const camField = field('Camera', cam), micField = field('Microphone', mic);
    root.append(
      el('div', { class: 'ps-tx-src-top' }, [preview, el('div', { class: 'ps-tx-src-side' }, [
        el('div', { class: 'ps-tx-row' }, [startBtn, el('span', { class: 'ham-spacer' }), el('span', { class: 'ps-nb-label', text: 'Sound' }), level]),
        encLine,
      ])]),
      el('div', { class: 'ps-form-row' }, [field('Picture', vSrc), camField, field('Sound', aSrc), micField]),
      el('div', { class: 'ps-form-row' }, [field('Video codec', vcodec), field('Audio codec', acodec), field('Channels', chans)]),
      el('div', { class: 'ps-form-row' }, [field('Picture size', res), field('Frame rate', fps), field('Key frames', keyint), field('Video rate', scale)]),
      note,
    );
    if (!sup.secure || !sup.videoEncoder) note.textContent = !sup.secure ? 'This page is not a secure context (HTTPS or localhost): the browser has no WebCodecs encoders and no camera here.' : 'This browser has no WebCodecs VideoEncoder: it cannot transmit.';

    const controls = { video: vSrc, camera: cam, audio: aSrc, mic, vcodec, acodec, channels: chans, resolution: res, fps, keyint, rateScale: scale };
    for (const [k, c] of Object.entries(controls)) {
      c.addEventListener('change', async () => {
        const v = c.value;
        const patch = { [k]: ['channels', 'rateScale'].includes(k) ? +v : ['fps', 'keyint'].includes(k) && v !== 'auto' ? +v : v };
        await tx.setPrefs(patch);
        // the plan's sound overhead follows the codec (config audio_codec), while the transmitter is off
        if (k === 'acodec' && (v === 'opus' || v === 'aac') && store.state.role === 'admin' && tx.txState === 'off' && store.state.tx0?.config?.audio_codec !== v) {
          tx.configure({ audio_codec: v }).catch((e) => showError(e, 'Audio codec'));
        }
        render();
      });
    }
    startBtn.addEventListener('click', async () => {
      startBtn.disabled = true;
      try {
        if (tx.sourcesLive) {
          if (['armed', 'on_air'].includes(tx.txState) && store.state.txMine) { showError(new Error('Switch the transmitter off first'), 'Source'); return; }
          tx.stopSources();
        } else {
          await tx.startSources();
          fillDevices();
        }
      } finally { startBtn.disabled = false; render(); }
    });

    async function fillDevices() {
      const d = await listDevices();
      const fill = (sel, list, def) => {
        const v = sel.value;
        sel.replaceChildren(el('option', { value: '', text: def }), ...list.filter((x) => x.id).map((x) => el('option', { value: x.id, text: x.label })));
        sel.value = list.some((x) => x.id === v) ? v : '';
      };
      fill(cam, d.cameras, 'Default camera');
      fill(mic, d.mics, 'Default microphone');
      cam.value = tx.prefs.camera || ''; mic.value = tx.prefs.mic || '';
    }
    fillDevices();

    function render() {
      const s = store.state, p = s.txPrefs, src = s.txSource, enc = s.txEncoders;
      for (const [k, c] of Object.entries(controls)) if (document.activeElement !== c && c.value !== String(p[k] ?? '')) c.value = String(p[k] ?? '');
      camField.hidden = p.video !== 'camera';
      micField.hidden = p.audio !== 'mic';
      chans.disabled = p.acodec === 'none';
      aSrc.disabled = p.acodec === 'none';
      // codecs this browser cannot encode
      for (const o of vcodec.options) { const ok = !enc || enc[o.value] !== false; o.disabled = !ok; o.textContent = `${VIDEO_CODECS.find(([v]) => v === o.value)[1]}${ok ? '' : ' (not in this browser)'}`; }
      for (const o of acodec.options) { if (o.value === 'none') continue; const ok = !enc || enc[o.value] !== false; o.disabled = !ok; o.textContent = `${AUDIO_CODECS.find(([v]) => v === o.value)[1]}${ok ? '' : ' (not in this browser)'}`; }
      const plan = s.txPlan ?? s.tx0?.plan;
      const r = plan?.recommended;
      if (r) {
        res.options[0].textContent = `Auto (${r.width}×${r.height})`;
        fps.options[0].textContent = `Auto (${r.fps} fps)`;
        keyint.options[0].textContent = `Auto (${r.keyint_s} s)`;
      }
      const live = src.video === 'live' || src.audio === 'live';
      const onAir = ['armed', 'on_air'].includes(s.tx0?.state) && s.txMine;
      // the codecs are declared to the muxer: no change while armed / on air
      vcodec.disabled = onAir; acodec.disabled = onAir; chans.disabled ||= onAir; vSrc.disabled = false;
      startBtn.textContent = live ? 'Stop source' : src.video === 'starting' ? 'Starting…' : 'Start source';
      startBtn.className = `ham-btn ham-btn-sm ${live ? '' : 'ham-btn-primary'}`;
      idle.hidden = src.video === 'live';
      idle.textContent = src.video === 'error' ? 'Source failed' : src.video === 'starting' ? 'Starting…' : 'Source off: Start source, or Arm starts it';
      const set = encoderSettings(plan, { resolution: p.resolution, fps: p.fps, keyintS: p.keyint, rateScale: p.rateScale });
      const L = s.txLocal?.enc;
      encLine.textContent = live && L?.video.codec
        ? `${L.video.codec} ${L.video.width}×${L.video.height} ${set.fps} fps · key every ${set.keyintFrames} · ${formatBitrate(L.video.bitrate)} ${L.video.bitrateMode} → out ${formatBitrate(L.video.outBps)}${L.audio.codec ? ` · ${L.audio.codec} ${formatBitrate(L.audio.bitrate)}` : ''}`
        : `will encode ${p.vcodec.toUpperCase()} ${set.width}×${set.height} ${set.fps} fps at ${formatBitrate(set.videoBps)}${p.acodec !== 'none' ? ` + ${p.acodec} ${formatBitrate(set.audioBps)}` : ''}`;
      if (src.message) note.textContent = src.message;
      else if (sup.secure && sup.videoEncoder) note.textContent = '';
    }
    const levelTimer = setInterval(() => {
      const v = Math.min(1, tx.acap.level());
      level.firstChild.style.width = `${(Math.sqrt(v) * 100).toFixed(0)}%`;
      level.setAttribute('aria-valuenow', v.toFixed(2));
    }, 80);
    const off = store.watch(['txPrefs', 'txSource', 'txEncoders', 'txPlan', 'tx0', 'txLocal', 'txMine'], render);
    render();
    return () => { off(); clearInterval(levelTimer); tx.vcap.canvas.remove(); };
  },
};
