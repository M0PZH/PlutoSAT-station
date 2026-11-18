// The transmit plan (api.md 7.4): what the channel carries and what the
// encoders aim at, for the configuration in force, and the table of every
// standard symbol rate at the current MODCOD (GET /api/tx/plan/table).
import { api } from '../../api/rest.js';
import { el, kvGrid } from '../util.js';
import { formatBitrate, formatSymRate, codeLabel, symRateLabel } from '../../freq.js';

export default {
  type: 'tx-plan',
  title: 'Transmit plan',
  description: 'TS capacity, the target video and audio bit rates, overheads and delays; the table of all symbol rates.',
  sizes: ['M', 'L'],
  size: 'L',
  mount(ctx) {
    const { store } = ctx;
    const g = kvGrid([
      ['rate', 'Symbol rate'], ['cap', 'TS capacity'], ['video', 'Video target'], ['audio', 'Audio'],
      ['over', 'Overhead'], ['rec', 'Recommended'], ['delay', 'Delays'],
    ], 'ps-kv-small');
    const table = el('table', { class: 'ps-nb-users ps-tx-table' });
    const tnote = el('p', { class: 'ham-faint ps-tx-tnote' });
    ctx.el.classList.add('ps-scroll');
    ctx.el.append(g.root, el('h4', { class: 'ps-tx-h4', text: 'All symbol rates at this MODCOD' }), table, tnote);

    function render() {
      const p = store.state.txPlan ?? store.state.tx0?.plan;
      if (!p) return;
      g.set('rate', `${formatSymRate(p.sym_rate)} (${p.sps} samples / symbol) · ${codeLabel(p.modcod, p.short)}${p.pilots ? ' pilots' : ''} · PLFRAME ${p.frame_ms} ms`);
      g.set('cap', `${formatBitrate(p.ts_capacity_bps)} (table ${formatBitrate(p.table_capacity_bps)})`);
      g.set('video', formatBitrate(p.video_bps));
      g.set('audio', `${p.audio_codec} ${formatBitrate(p.audio_bps)}`);
      const o = p.overhead || {};
      g.set('over', `PSI ${formatBitrate(o.psi_bps)} · PCR ${formatBitrate(o.pcr_bps)} · audio TS ${formatBitrate(o.audio_ts_bps)} · video PES ${formatBitrate(o.video_pes_bps)} · margin ${((o.margin ?? 0) * 100).toFixed(0)} %`);
      const r = p.recommended || {};
      g.set('rec', `${r.width}×${r.height} ${r.fps} fps · key frame ${r.keyint_s} s (${r.keyint_frames}) · Opus ${formatBitrate(r.opus_bps)} / ${r.opus_frame_ms} ms`);
      const m = p.mux || {};
      const psi = m.sdt_interval_ms != null && m.sdt_interval_ms !== m.psi_interval_ms ? `PAT/PMT ${m.psi_interval_ms} ms, SDT ${m.sdt_interval_ms} ms` : `PSI ${m.psi_interval_ms} ms`;
      const kf = m.keyframe;
      g.set('delay', `mux delay ${m.delay_ms} ms${m.keyframe_ms != null ? ` (key frame ${m.keyframe_ms} ms${kf ? `, ${kf.mode}${kf.source === 'measured' ? ` measured ${kf.ratio}×` : ''}` : ''})` : ''} · queue ${m.queue_max_ms} ms · ${psi} · PCR ${m.pcr_interval_ms} ms · audio PES ${m.audio_pes_ms} ms`);
      ctx.setStatus(formatBitrate(p.video_bps));
    }

    let key = '';
    async function loadTable() {
      const c = store.state.tx0?.config;
      if (!c) return;
      const q = { modcod: c.modcod, pilots: c.pilots, ...(c.short ? { short: true } : {}), rolloff: c.rolloff, audio_codec: c.audio_codec };
      const k = JSON.stringify({ ...q, sr: c.sym_rate });
      if (k === key) return;
      key = k;
      try {
        const rows = await api.txPlanTable(q);
        const cur = c.sym_rate;
        table.replaceChildren(
          el('thead', {}, [el('tr', {}, ['Rate', 'TS', 'Video', 'Audio', 'Picture', 'Delay'].map((h) => el('th', { text: h })))]),
          el('tbody', {}, rows.map((p) => el('tr', { class: Math.abs((p.sym_rate_config ?? p.sym_rate) - cur) < 1 ? 'is-mine' : '' }, [
            symRateLabel(p.sym_rate_config ?? p.sym_rate), formatBitrate(p.ts_capacity_bps), formatBitrate(p.video_bps), formatBitrate(p.audio_bps),
            `${p.recommended?.width}×${p.recommended?.height} ${p.recommended?.fps}`, `${Math.round(p.mux?.delay_ms ?? 0)} ms`,
          ].map((t) => el('td', { text: t }))))),
        );
        tnote.textContent = `${codeLabel(c.modcod, c.short)}${c.pilots ? ', pilots' : ''}, ${c.audio_codec}; the highlighted row is configured.`;
      } catch (e) { tnote.textContent = `Table: ${e.message}`; key = ''; }
    }

    const off = store.watch(['txPlan', 'tx0'], () => { render(); loadTable(); });
    render(); loadTable();
    return off;
  },
};
