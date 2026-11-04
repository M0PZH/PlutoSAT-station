// Receiver status of the selected slot: lock steps, MODCOD search, MER
// against the MODCOD threshold, frequency offset, BER, counters, TS rate.
import { LockStatus, MerMeter, TrendChart, dvbs2 } from 'hamui';
import { modcodLabel, formatSymRate, formatOffset, formatBitrate, formatBer, unavailableReason } from '../../freq.js';
import { el, kvGrid, fmt } from '../util.js';

const STATE_TEXT = {
  idle: ['Stopped', ''], searching: ['Searching', 'warn'], searching_modcod: ['Searching MODCOD', 'warn'],
  acquiring: ['Acquiring', 'warn'], locked: ['Locked', 'rx'], lost: ['Lost lock', 'tx'], error: ['Error', 'tx'],
};

/** Lock step for a status: 0 search, 1 frame sync check, 2 decode, 3 TS, 4 = all done. */
export function lockStage(s) {
  if (!s || !s.running) return 0;
  if (s.state === 'locked') return s.ts_rate_pps > 0 ? 4 : 3;
  if (s.state === 'acquiring') return 2;
  if (s.fs_state === 'check') return 1;
  if (s.fs_state === 'locked') return 2;
  return 0;
}

export default {
  type: 'datv-status',
  title: 'Receiver',
  description: 'Lock state, MER, frequency offset, BER and counters of the selected receive slot.',
  sizes: ['M', 'L'],
  size: 'L',
  options: [
    { key: 'counters', type: 'toggle', label: 'Show all counters', default: true, sizes: ['L'] },
    { key: 'trend', type: 'toggle', label: 'MER history', default: true, sizes: ['L'] },
  ],
  mount(ctx) {
    const { store, options: o, size } = ctx;
    const n = store.state.slot;
    const root = el('div', { class: 'ps-status' });
    ctx.el.append(root);
    const head = el('div', { class: 'ps-status-head' });
    const badge = el('span', { class: 'ham-badge', text: '—' });
    const lockEl = el('div');
    head.append(badge, lockEl);
    const scanEl = el('div', { class: 'ps-scan ham-text-sm', 'aria-live': 'polite' });
    const merEl = el('div');
    root.append(head, scanEl, el('div', { class: 'ham-meters' }, [merEl]));
    const lock = new LockStatus(lockEl, { steps: ['Search', 'Sync', 'Decode', 'TS'], label: `Slot ${n} lock` });
    const mer = new MerMeter(merEl, { modcod: 'QPSK 2/3', min: -4, max: 16 });
    let trend = null;
    if (size === 'L' && o.trend) {
      const tEl = el('div', { class: 'ps-trend' });
      root.append(tEl);
      trend = new TrendChart(tEl, { points: 300, unit: 'dB', label: 'MER history' });
    }
    const main = kvGrid([
      ['modcod', 'MODCOD'], ['sr', 'Symbol rate'], ['esn0', 'Es/N0'], ['freq', 'Freq. offset'],
      ['ber_pre', 'BER pre-FEC'], ['ber_post', 'BER post-LDPC'], ['ts', 'TS rate'], ['frames', 'BBFRAMEs'],
      ['service', 'Service'], ['err', 'Errors'],
    ], 'ps-kv-2');
    root.append(main.root);
    let more = null;
    if (size === 'L' && o.counters) {
      more = kvGrid([
        ['ldpc', 'LDPC frames / not converged'], ['bch', 'BCH corrected / failed'], ['ts_packets', 'TS packets'], ['cc', 'TS CC errors'],
        ['fs', 'Sync found / lost'], ['acq', 'Carrier acq. / false lock'], ['pkt', 'Packets dropped'], ['agc', 'AGC gain'],
        ['llrq', 'LLR queue waiting / dropped'], ['itcap', 'Iteration cap'],
      ], 'ps-kv-2 ps-kv-small');
      root.append(more.root);
    }

    let lastModcod = null;
    const update = () => {
      const s = store.state[`status${n}`], slot = store.state[`rx${n}`];
      if (slot && !slot.available) {
        badge.textContent = 'Not available'; badge.className = 'ham-badge';
        scanEl.textContent = unavailableReason(n, store.state.info || {});
        lock.set(0); mer.setOff(true, '—');
        return;
      }
      const [text, tone] = STATE_TEXT[s?.state] ?? [s?.state ?? '—', ''];
      badge.textContent = text;
      badge.className = `ham-badge${tone ? ` ham-badge-${tone}` : ''}`;
      lock.set(lockStage(s));
      ctx.setStatus(s?.running ? `slot ${n}` : `slot ${n} · stopped`);
      // MODCOD search progress
      if (s?.state === 'searching_modcod' && s.scan) {
        const sc = s.scan;
        scanEl.textContent = `Trying ${modcodLabel(sc.modcod)}, pilots ${sc.pilots ? 'on' : 'off'} (${sc.index + 1}/${sc.count}, pass ${sc.pass}) · ${fmt(sc.elapsed_s, 1)} / ${fmt(sc.dwell_s, 1)} s`;
      } else if (s?.state === 'error') scanEl.textContent = s.error || 'error';
      else if (s?.state === 'lost' && s.modcod_auto) scanEl.textContent = `Lost lock; holding ${modcodLabel(s.modcod)} before scanning again`;
      else scanEl.textContent = '';
      scanEl.dataset.tone = s?.state === 'error' ? 'tx' : '';

      const mc = s?.modcod ? modcodLabel(s.modcod) : null;
      if (mc && mc !== lastModcod) {
        lastModcod = mc;
        const m = dvbs2.getModcod(mc);
        if (m) {
          mer.setModcod(m);
          trend?.setThresholds([{ value: m.esn0, color: 'warn', label: `${m.name} QEF ${m.esn0.toFixed(2)} dB` }]);
        }
      }
      if (s?.mer_db != null && s.locked) { mer.setOff(false); mer.set(s.mer_db); trend?.push(s.mer_db); }
      else mer.setOff(true, '—');

      const locked = !!s?.locked;
      main.set('modcod', mc ? `${mc}${s.modcod_auto ? ' (auto)' : ''} · pilots ${s.pilots ? 'on' : 'off'}` : '—');
      main.set('sr', s ? formatSymRate(s.sym_rate) : '—');
      main.set('esn0', s?.esn0_db != null ? `${s.esn0_db.toFixed(1)} dB` : '—');
      main.set('freq', formatOffset(s?.freq_hz));
      main.set('ber_pre', formatBer(s?.ber_pre), s?.ber_pre > 0.05 ? 'warn' : '');
      main.set('ber_post', formatBer(s?.ber_post), s?.ber_post > 0 ? 'tx' : '');
      main.set('ts', locked ? `${formatBitrate(s.ts_bitrate)} · ${s.ts_rate_pps?.toFixed(0)} pkt/s` : '—');
      main.set('frames', s ? `${s.frame_rate?.toFixed(1) ?? '—'} /s · ${s.counters?.frames ?? 0}` : '—');
      main.set('service', s?.service ? [s.service.name, s.service.provider].filter(Boolean).join(' · ') : '—');
      const c = s?.counters || {};
      const errs = (c.bch_failed || 0) + (c.ts_cc_errors || 0) + (c.crc_errors || 0) + (c.pkt_dropped || 0) + (c.overflows || 0);
      main.set('err', s?.error ? s.error : s ? `${errs}` : '—', s?.error || errs ? 'warn' : '');
      if (more) {
        // LDPC not converged in 30 iterations is no loss by itself: BCH decides
        // (e.g. a wrong parity bit after an interference burst); BCH failed warns
        more.set('ldpc', `${c.ldpc_frames ?? 0} / ${c.ldpc_failed ?? 0}`);
        more.set('bch', `${c.bch_corrected ?? 0} / ${c.bch_failed ?? 0}`, c.bch_failed ? 'warn' : '');
        more.set('ts_packets', c.ts_packets ?? 0);
        more.set('cc', c.ts_cc_errors ?? 0, c.ts_cc_errors ? 'warn' : '');
        more.set('fs', `${c.fs_found ?? 0} / ${c.fs_lost ?? 0}`);
        more.set('acq', `${c.carrier_acq ?? 0} / ${c.false_lock ?? 0}`);
        more.set('pkt', c.pkt_dropped ?? 0, c.pkt_dropped ? 'warn' : '');
        more.set('agc', s?.agc_gain != null ? s.agc_gain.toFixed(2) : '—');
        // RX core 2.0: the frames of both slots share the LDPC decoder
        // through the DDR LLR queue (null on 1.x)
        const q = s?.llrq;
        more.set('llrq', q ? `${q.depth} (most ${q.depth_max}) / ${q.dropped}` : '—', q?.dropped || q?.axi_errors ? 'warn' : '');
        more.set('itcap', q ? (q.max_it_lo >= 63 ? 'none' : `${q.max_it_lo} it. above ${q.qhi} waiting`) : '—');
      }
    };
    const release = store.station.want([`rx${n}.status`]);
    const off = store.watch([`status${n}`, `rx${n}`], update);
    update();
    return () => { off(); release(); lock.destroy(); mer.destroy?.(); trend?.destroy(); };
  },
};
