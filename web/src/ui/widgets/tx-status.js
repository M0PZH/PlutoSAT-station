// The transmitter's live status (tx.status, 5 Hz) with this browser's
// encoder and uplink figures and the latency: the daemon's queue and air
// waits, the glass-to-air estimate, and the glass-to-screen latency read
// back from the test pattern's clock code in the previews.
import { kvGrid } from '../util.js';
import { formatBitrate, formatMHz, formatSymRate, codeLabel } from '../../freq.js';
import { keyframeText, powerText } from '../../tx/plan.js';

const ms = (v, d = 0) => (v == null || !Number.isFinite(v) ? '—' : `${v.toFixed(d)} ms`);
const pct = (v) => (v == null || !Number.isFinite(v) ? '—' : `${v.toFixed(1)} %`);
const lat = (s) => (s ? `median ${s.median} · p90 ${s.p90} · min ${s.min} · max ${s.max} ms (${s.count} frames)` : '—');

export default {
  type: 'tx-status',
  title: 'Transmit status',
  description: 'PLFRAMEs, TS rates, the mux queue, bit rates, drops and latency (tx.status), and this browser\'s encoder.',
  sizes: ['M', 'L', 'XL'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const g = kvGrid([
      ['state', 'State'], ['rf', 'On air'], ['power', 'Output'], ['radio', 'AD9363'],
      ['frames', 'PLFRAMEs'], ['underruns', 'Underruns / errors'],
      ['ts', 'TS'], ['media', 'Media into the mux'], ['queue', 'Mux queue'], ['keyframe', 'Key-frame buffer'],
      ['enc', 'Encoder'], ['encLat', 'Capture → encoded'], ['rate', 'Rate control'],
      ['uplink', 'Uplink sent'], ['upstat', 'Uplink at the station'], ['drops', 'Drops'],
      ['daemon', 'Station latency'], ['g2a', 'Glass → air (estimate)'], ['g2p', 'Glass → preview (tx0)'], ['g2d', 'Glass → downlink (rx0)'],
      ['cpu', 'TX thread CPU'],
    ], 'ps-kv-small ps-tx-status');
    ctx.el.classList.add('ps-scroll');
    ctx.el.append(g.root);

    function render() {
      const s = store.state, st = s.txStatus, L = s.txLocal, slot = s.tx0;
      const state = st?.state ?? slot?.state ?? 'off';
      g.set('state', `${state}${st?.reason ? ` (${st.reason})` : ''}${st?.error ? ` — ${st.error}` : ''}`, state === 'on_air' ? 'tx' : st?.error ? 'warn' : '');
      if (st?.freq_hz != null) {
        g.set('rf', `${formatMHz(st.freq_hz, 4)} MHz · LO ${formatMHz(st.tx_lo_hz, 4)} · ${formatSymRate(st.sym_rate)} (${st.sps?.text ?? '—'}) · ${codeLabel(st.modcod, st.short)}${st.pilots ? ' pilots' : ''} · ${st.atten_db} dB · ${(st.on_air_s ?? 0).toFixed(0)} s`);
        g.set('radio', st.radio ? `LO ${formatMHz(st.radio.tx_lo_hz, 4)} · ${st.radio.atten_db} dB · DAC ${(st.radio.dac_rate_hz / 1e6).toFixed(2)} MS/s` : '—');
      } else { g.set('rf', '—'); g.set('radio', '—'); }
      g.set('power', st?.power ? powerText(st.power) : '—');
      g.set('keyframe', keyframeText(st?.keyframe));
      const f = st?.frames;
      g.set('frames', f ? `data ${f.data} · dummy ${f.dummy} · ${f.rate?.toFixed(1)}/s · in flight ${f.in_flight} · FIFO ${f.fifo_frames}` : '—', f?.dummy > 5 ? 'warn' : '');
      g.set('underruns', f ? `${f.underruns} · length ${f.len_errors} · header ${f.hdr_errors}` : '—', f && f.len_errors + f.hdr_errors > 0 ? 'warn' : '');
      const r = st?.rates;
      g.set('ts', r ? `capacity ${formatBitrate(r.ts_capacity_bps)} · out ${formatBitrate(r.ts_out_bps)} · useful ${formatBitrate(r.ts_useful_bps)} · null ${pct(r.null_pct)}` : '—');
      g.set('media', r ? `video ${formatBitrate(r.video_bps)} / ${formatBitrate(r.target_video_bps)} · audio ${formatBitrate(r.audio_bps)} / ${formatBitrate(r.target_audio_bps)} · in ${formatBitrate(r.in_bps)}` : '—');
      const m = st?.mux;
      g.set('queue', m ? `${ms(m.queue_ms, 1)} of ${ms(m.queue_max_ms)} · ${m.queue_items} items · delay ${ms(m.delay_ms)} · late AUs ${m.late_aus}` : '—', m && m.queue_ms > m.queue_max_ms * 0.5 ? 'warn' : '');
      const e = L?.enc;
      g.set('enc', e?.video.codec ? `${e.video.codec} ${e.video.width}×${e.video.height} · ${formatBitrate(e.video.bitrate)} → ${formatBitrate(e.video.outBps)} · ${e.video.fps.toFixed(1)} fps · keys ${e.counters.keyFrames} · local drops ${e.counters.dropped}${e.video.skip > 1 ? ` · every ${e.video.skip}. frame` : ''}${e.audio.codec ? ` · ${e.audio.codec} ${formatBitrate(e.audio.outBps)}` : ''}` : 'not running', e?.counters.dropped ? 'warn' : '');
      g.set('encLat', e?.encodeMs != null ? `${ms(e.encodeMs, 1)}${L.capture.captureAgeMs ? ` (+ ${ms(L.capture.captureAgeMs, 0)} camera to canvas)` : ''} · key frame ${e.keyBytes} B, others ~${e.deltaBytes} B` : '—');
      g.set('rate', L?.rateTarget ? `target ${formatBitrate(L.rateTarget)} × ${(L.rateFactor * 100).toFixed(0)} %${L.rateReason ? ` (${L.rateReason})` : ''}` : '—', L?.rateFactor < 0.95 ? 'warn' : '');
      const sent = L?.sent;
      g.set('uplink', sent ? `video ${sent.video} AUs · audio ${sent.audio} · ${((sent.videoBytes + sent.audioBytes) / 1e3).toFixed(0)} kB · socket buffer ${L.buffered} B · RTT ${ms(L.rtt, 1)} · send drops ${sent.sendDrops}` : '—', sent?.sendDrops ? 'warn' : '');
      const u = st?.uplink;
      g.set('upstat', u ? `video ${u.video_in} (${u.video_accepted} taken) · audio ${u.audio_in} · not on air ${u.not_on_air} · stale ${u.stale} · bad ${u.bad} · gaps ${u.seq_gaps} · clock resets ${u.clock_resets}` : '—', u && u.bad + u.seq_gaps > 0 ? 'warn' : '');
      g.set('drops', u ? `video dropped ${u.video_dropped} · skipped ${u.video_skipped} · audio ${u.audio_dropped} · key frame requests ${u.keyframe_requests}` : '—', u && u.video_dropped + u.audio_dropped > 0 ? 'warn' : '');
      const l = st?.latency;
      g.set('daemon', l ? `queue ${ms(l.queue_wait_ms, 1)} (max ${ms(l.queue_wait_max_ms, 0)}) + air wait ${ms(l.air_wait_ms, 1)} → ${ms(l.daemon_to_air_ms, 0)}` : '—');
      g.set('g2a', L?.glassToAir != null && state === 'on_air' ? `${ms(L.glassToAir)} (capture + encode + uplink + station + the frame's air time)` : '—');
      g.set('g2p', lat(s.txLatency?.preview));
      g.set('g2d', lat(s.txLatency?.downlink));
      g.set('cpu', st?.cpu_pct != null ? pct(st.cpu_pct) : '—');
      ctx.setStatus(state === 'on_air' && r ? formatBitrate(r.ts_useful_bps) : state);
    }
    const off = store.watch(['txStatus', 'txLocal', 'txLatency', 'tx0'], render);
    render();
    return off;
  },
};
