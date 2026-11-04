// The analysis of a stutter.mjs recording: freezes and jumps of the clock
// code on screen, with what happened around each freeze.
//
//   node test/e2e/stutter-analyse.mjs RUN.json [--freeze-ms 150] [--verbose]
import { readFileSync } from 'node:fs';

const q = (a, p) => { if (!a.length) return null; const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(p * s.length))]; };
const r0 = (v) => (v == null ? null : Math.round(v));
const MOD = 1 << 20;
const codeDiff = (a, b) => ((b - a) % MOD + MOD) % MOD;   // b after a, ms of capture time

export function analyse(d, { freezeMs = 150, verbose = false } = {}) {
  const out = [];
  const say = (s) => out.push(s);
  const t0 = d.t0;
  // the picture changes: draws whose code differs from the one before (a
  // camera that repeats a frame shows the same code again: that is a hold too)
  const draws = [];
  for (const x of d.draws) {
    if (x[0] < t0) continue;
    if (draws.length && x[1] != null && x[1] === draws[draws.length - 1][1]) continue;
    draws.push(x);
  }
  const drawn = d.draws.filter((x) => x[0] >= t0).length;
  const valid = draws.filter((x) => x[1] != null);
  const dur = draws.length ? (draws[draws.length - 1][0] - draws[0][0]) / 1000 : 0;
  say(`== ${d.label}: ${dur.toFixed(1)} s measured, ${drawn} frames drawn, ${draws.length} different pictures (${(draws.length / Math.max(1, dur)).toFixed(1)} per s), clock code read on ${valid.length}`);
  const pl = d.plan;
  const mux = d.snaps.findLast((x) => x.tx?.mux)?.tx.mux;
  if (pl) say(`plan: video ${r0(pl.video_bps)} bit/s, TS ${r0(pl.ts_capacity_bps)} bit/s, fps ${pl.recommended?.fps}, keyint ${pl.recommended?.keyint_s} s; mux delay ${mux?.delay_ms} ms, queue max ${mux?.queue_max_ms} ms`);
  // latency (glass to screen) and holds
  const lat = valid.map((x) => codeDiff(x[1], Math.round(x[0]) % MOD));
  say(`glass->screen latency: median ${q(lat, 0.5)} p10 ${q(lat, 0.1)} p90 ${q(lat, 0.9)} max ${q(lat, 1)} ms`);
  const holds = [], freezes = [], jumps = [];
  for (let i = 0; i + 1 < draws.length; i++) {
    const a = draws[i], b = draws[i + 1];
    const hold = b[0] - a[0];
    holds.push(hold);
    const content = a[1] != null && b[1] != null ? codeDiff(a[1], b[1]) : null;
    if (hold >= freezeMs) freezes.push({ i, start: a[0], end: b[0], hold, content, latA: a[1] != null ? codeDiff(a[1], Math.round(a[0]) % MOD) : null, latB: b[1] != null ? codeDiff(b[1], Math.round(b[0]) % MOD) : null });
    if (content != null && content - hold > 100 && content < 60000) jumps.push({ at: b[0], content, hold });
  }
  // the gap before the first draw of the run is not a freeze; the end too
  const iv = q(holds, 0.5);
  const hist = [100, 150, 250, 500, 1000].map((th) => `>=${th}: ${holds.filter((h) => h >= th).length}`).join(', ');
  say(`frame holds: median ${iv?.toFixed(1)} ms, p99 ${q(holds, 0.99)?.toFixed(0)} ms, max ${q(holds, 1)?.toFixed(0)} ms; ${hist}`);
  const frozen = freezes.reduce((s, f) => s + f.hold, 0);
  say(`freezes (>= ${freezeMs} ms): ${freezes.length}, ${(freezes.length / Math.max(1, dur) * 60).toFixed(1)} per minute, frozen ${(frozen / 1000).toFixed(1)} s (${(100 * frozen / 1000 / Math.max(1, dur)).toFixed(1)} %), durations ms: ${freezes.map((f) => r0(f.hold)).join(' ')}`);
  say(`jumps (content advanced > hold + 100 ms): ${jumps.length}${jumps.length ? `: ${jumps.slice(0, 30).map((j) => `+${r0(j.content - j.hold)}`).join(' ')}` : ''}`);
  // rAF and long tasks
  const raf = d.raf.filter((x) => x[0] >= t0);
  const rafGaps = [];
  for (let i = 1; i < raf.length; i++) { const g = raf[i][0] - raf[i - 1][0]; if (g > 50) rafGaps.push([raf[i - 1][0], g]); }
  say(`rAF: ${raf.length} callbacks, gaps > 50 ms: ${rafGaps.length} (max ${r0(Math.max(0, ...rafGaps.map((g) => g[1])))} ms); long tasks: ${d.longtasks.filter((x) => x[0] >= t0).length} (max ${r0(Math.max(0, ...d.longtasks.map((x) => x[1])))} ms)`);

  // downlink video arrivals
  const vin = d.vin.filter((x) => x[0] >= t0 - 2000);
  const gaps = [];
  for (let i = 1; i < vin.length; i++) gaps.push(vin[i][0] - vin[i - 1][0]);
  const keys = vin.filter((x) => x[4]);
  const keySizes = keys.map((x) => x[5]), delta = vin.filter((x) => !x[4]).map((x) => x[5]);
  say(`rx0 video AUs: ${vin.length}, key ${keys.length} (bytes median ${q(keySizes, 0.5)} max ${q(keySizes, 1)}), delta bytes median ${q(delta, 0.5)} p90 ${q(delta, 0.9)} max ${q(delta, 1)}`);
  say(`  inter-arrival ms: median ${q(gaps, 0.5)?.toFixed(1)} p90 ${q(gaps, 0.9)?.toFixed(1)} p99 ${q(gaps, 0.99)?.toFixed(1)} max ${q(gaps, 1)?.toFixed(0)}; gaps >= 150 ms: ${gaps.filter((g) => g >= 150).length}, seq gaps ${vin.reduce((s, x) => s + x[7], 0)}, discontinuities ${vin.reduce((s, x) => s + x[8], 0)}`);
  // lateness: PTS-PCR lead (on air), daemon receive vs DTS (air + mux), browser arrival vs daemon receive (WebSocket)
  const lead = vin.filter((x) => x[3] != null && x[3] >= 0 && x[1] != null).map((x) => (x[1] - x[3]) / 90);
  if (lead.length) say(`  PTS-PCR lead ms: min ${q(lead, 0)?.toFixed(0)} p10 ${q(lead, 0.1)?.toFixed(0)} median ${q(lead, 0.5)?.toFixed(0)}`);
  const air = vin.filter((x) => x[6] != null && x[6] > 0 && x[2] != null).map((x) => x[6] / 1000 - x[2] / 90);
  if (air.length) { const m = Math.min(...air); say(`  daemon receive - DTS (relative, ms): p50 ${(q(air, 0.5) - m).toFixed(0)} p90 ${(q(air, 0.9) - m).toFixed(0)} p99 ${(q(air, 0.99) - m).toFixed(0)} max ${(q(air, 1) - m).toFixed(0)}`); }
  const ws = vin.filter((x) => x[6] != null && x[6] > 0).map((x) => x[0] - x[6] / 1000);
  if (ws.length) { const m = Math.min(...ws); say(`  browser arrival - daemon receive (relative, ms): p50 ${(q(ws, 0.5) - m).toFixed(0)} p90 ${(q(ws, 0.9) - m).toFixed(0)} p99 ${(q(ws, 0.99) - m).toFixed(0)} max ${(q(ws, 1) - m).toFixed(0)}`); }
  const arrDts = vin.filter((x) => x[2] != null).map((x) => x[0] - x[2] / 90);
  if (arrDts.length) { const m = Math.min(...arrDts); say(`  browser arrival - DTS (relative, ms): p50 ${(q(arrDts, 0.5) - m).toFixed(0)} p90 ${(q(arrDts, 0.9) - m).toFixed(0)} p99 ${(q(arrDts, 0.99) - m).toFixed(0)} max ${(q(arrDts, 1) - m).toFixed(0)}`); }
  const ain = d.ain.filter((x) => x[0] >= t0 - 2000);
  const ag = []; for (let i = 1; i < ain.length; i++) ag.push(ain[i][0] - ain[i - 1][0]);
  say(`rx0 audio frames: ${ain.length}, inter-arrival median ${q(ag, 0.5)?.toFixed(1)} max ${q(ag, 1)?.toFixed(0)} ms`);

  // encoder and uplink
  const enc = d.enc.filter((x) => x[0] >= t0 && x[1] === 1);
  const ek = enc.filter((x) => x[3]), ed = enc.filter((x) => !x[3]);
  const encDur = enc.length > 1 ? (enc[enc.length - 1][0] - enc[0][0]) / 1000 : 1;
  say(`encoder video: ${enc.length} AUs (${(enc.length / encDur).toFixed(1)} fps), ${r0(enc.reduce((s, x) => s + x[2], 0) * 8 / encDur)} bit/s, key ${ek.length} (bytes ${ek.map((x) => x[2]).join(' ')}), delta median ${q(ed.map((x) => x[2]), 0.5)} p90 ${q(ed.map((x) => x[2]), 0.9)}`);
  const up = d.up.filter((x) => x[0] >= t0);
  const ub = up.map((x) => x[4]);
  say(`uplink: ${up.length} messages, ${up.filter((x) => !x[5]).length} not sent, socket buffered max ${q(ub, 1)} bytes`);

  // counters over the run (snapshots)
  const sn = d.snaps.filter((x) => x.t >= t0);
  if (sn.length > 1) {
    const a = sn[0], b = sn[sn.length - 1];
    const dl = (f) => { try { return f(b) - f(a); } catch { return null; } };
    say(`tx.status delta: late_aus ${dl((x) => x.tx.mux.late_aus)} late_video ${dl((x) => x.tx.mux.late_video)} video_dropped ${dl((x) => x.tx.uplink.video_dropped)} video_skipped ${dl((x) => x.tx.uplink.video_skipped)} audio_dropped ${dl((x) => x.tx.uplink.audio_dropped)} underruns ${dl((x) => x.tx.frames.underruns)} clock_resets ${dl((x) => x.tx.uplink.clock_resets)} seq_gaps ${dl((x) => x.tx.uplink.seq_gaps)}; cpu ${b.tx?.cpu}`);
    say(`  tx.status at the end: ${JSON.stringify({ uplink: b.tx?.uplink, mux: b.tx?.mux, frames: b.tx?.frames, latency: b.tx?.latency, rates: b.tx?.rates })}`);
    say(`rx.status delta: bch_failed ${dl((x) => x.rx.c.bch_failed)} ldpc_failed ${dl((x) => x.rx.c.ldpc_failed)} fs_lost ${dl((x) => x.rx.c.fs_lost)} ts_cc_errors ${dl((x) => x.rx.c.ts_cc_errors)} pkt_dropped ${dl((x) => x.rx.c.pkt_dropped)} discontinuities ${dl((x) => x.rx.c.discontinuities)} watchdog ${dl((x) => x.rx.c.watchdog)}; modcod ${b.rx?.modcod} mer ${b.rx?.mer}`);
    say(`player delta: shown ${dl((x) => x.pl.v.shown)} late ${dl((x) => x.pl.v.late)} overflow ${dl((x) => x.pl.v.overflow)} skipped ${dl((x) => x.pl.v.skipped)} timelines ${dl((x) => x.pl.sync.timelines)} resyncs ${dl((x) => x.pl.sync.videoDrops)} arrival late ${dl((x) => x.pl.arrival.late)} trims ${dl((x) => x.pl.arrival.trims)} underruns ${dl((x) => x.pl.a.underruns)} audio drops ${dl((x) => x.pl.a.drops)}; clock ${b.pl?.clock}, audio fill/target ${b.pl?.a?.fill?.toFixed?.(3)}/${b.pl?.a?.target?.toFixed?.(3)} jitter ${b.pl?.a?.jitter?.toFixed?.(3)}`);
    say(`  socket: ${JSON.stringify(b.sock)}; encoder ${JSON.stringify(b.enc)}`);
  }
  // events by type
  const ev = d.ev.filter((x) => x[0] >= t0);
  const byType = {};
  for (const e of ev) byType[e[1]] = (byType[e[1]] ?? 0) + 1;
  say(`player events: ${JSON.stringify(byType)}`);

  // each freeze with its surroundings
  const counterAt = (t, f) => { let v = null; for (const s of sn) { if (s.t > t) break; try { v = f(s); } catch { /* */ } } return v; };
  const causes = {};
  for (const f of freezes) {
    const w0 = f.start - 1500, w1 = f.end;
    const e = ev.filter((x) => x[0] >= w0 && x[0] <= w1 + 50).map((x) => `${x[1]}@${r0(x[0] - f.start)}${Object.keys(x[2]).length ? JSON.stringify(Object.fromEntries(Object.entries(x[2]).map(([k, v]) => [k, typeof v === 'number' ? Math.round(v) : v]))) : ''}`);
    const vv = vin.filter((x) => x[0] >= w0 && x[0] <= w1);
    let maxGap = 0, gapAt = null;
    for (let i = 1; i < vv.length; i++) { const g = vv[i][0] - vv[i - 1][0]; if (g > maxGap) { maxGap = g; gapAt = vv[i - 1][0] - f.start; } }
    const kk = vv.filter((x) => x[4]).map((x) => `key ${x[5]}B@${r0(x[0] - f.start)}`);
    const lt = d.longtasks.filter((x) => x[0] + x[1] >= f.start - 200 && x[0] <= f.end).map((x) => `${r0(x[1])}ms@${r0(x[0] - f.start)}`);
    const rg = rafGaps.filter((g) => g[0] + g[1] >= f.start && g[0] <= f.end).map((g) => `${r0(g[1])}ms@${r0(g[0] - f.start)}`);
    const late0 = counterAt(f.start - 1500, (s) => s.tx.mux.late_aus), late1 = counterAt(f.end + 500, (s) => s.tx.mux.late_aus);
    const bch0 = counterAt(f.start - 1500, (s) => s.rx.c.bch_failed), bch1 = counterAt(f.end + 300, (s) => s.rx.c.bch_failed);
    const sk0 = counterAt(f.start - 2500, (s) => s.tx.uplink.video_dropped + s.tx.uplink.video_skipped), sk1 = counterAt(f.end, (s) => s.tx.uplink.video_dropped + s.tx.uplink.video_skipped);
    const tags = [];
    if (sk1 - sk0 > 0) tags.push('uplink-drop');
    if (bch1 - bch0 > 0) tags.push('rx-frame-failure');
    if (late1 - late0 > 0) tags.push('mux-late');
    if (maxGap >= f.hold * 0.6) tags.push('arrival-gap');
    if (e.some((x) => x.startsWith('arrivalLate'))) tags.push('arrival-clock-late');
    if (e.some((x) => x.startsWith('vqDropped'))) tags.push('dropped-late');
    if (e.some((x) => x.startsWith('_newTimeline') || x.startsWith('configureVideo'))) tags.push('decoder-restart');
    if (lt.length || rg.length) tags.push('main-thread');
    if (kk.length) tags.push('key-frame');
    const key = tags.join('+') || 'none';
    causes[key] = (causes[key] ?? 0) + 1;
    if (verbose || freezes.length <= 40) {
      say(`  freeze ${r0(f.hold)} ms at +${((f.start - t0) / 1000).toFixed(2)} s, content +${f.content}, latency ${f.latA} -> ${f.latB}; [${tags.join(' ')}] max arrival gap ${r0(maxGap)} ms @${r0(gapAt)}; ${kk.join(' ')}; late_aus +${late1 - late0}, bch +${bch1 - bch0}, uplink dropped+skipped +${sk1 - sk0}; ${lt.length ? `longtasks ${lt.join(' ')}; ` : ''}${rg.length ? `rAF gaps ${rg.join(' ')}; ` : ''}events ${e.slice(-8).join(' ')}`);
    }
  }
  say(`freeze tags: ${JSON.stringify(causes)}`);
  if (d.errors?.length) say(`page messages: ${d.errors.slice(0, 10).join(' | ')}`);
  return { text: out.join('\n'), freezes, jumps, holds };
}

if (process.argv[1] && process.argv[1].endsWith('stutter-analyse.mjs')) {
  const file = process.argv[2];
  const fm = process.argv.indexOf('--freeze-ms');
  const d = JSON.parse(readFileSync(file, 'utf8'));
  console.log(analyse(d, { freezeMs: fm > 0 ? +process.argv[fm + 1] : 150, verbose: process.argv.includes('--verbose') }).text);
}
