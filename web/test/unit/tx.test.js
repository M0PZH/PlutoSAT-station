// DATV transmit (src/tx): the uplink framing, the /ws/tx link, frequency
// checks, the encoder settings from the plan, codec strings, the rate
// control, the audio time stamps, the clock code, the arm summary.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { upMessage, parseUpHeader, UP_KIND, UP_HEADER, toBase64, streamDecl, UpSeq, TxLink } from '../../src/tx/uplink.js';
import {
  checkTxConfig, encoderSettings, h264Level, videoCodecStrings, videoEncoderConfig, audioEncoderConfig, RateController, StampClock,
  armSummaryRows, powerAt, powerText, keyframeText, reasonText, isAlarmReason, glassToAirMs, downlinkOfUplink, rxForTx, snapResolution, occupiedHz,
  rxPathIsLoopback, armSecondsLeft,
} from '../../src/tx/plan.js';
import { codeCells, codeLayout, readCode, codeLatency, LatencyStats, CODE_MOD } from '../../src/tx/clockcode.js';
import { planQuery } from '../../src/api/rest.js';

test('uplink header: 32 bytes, little-endian, api.md 7.3', () => {
  const payload = new Uint8Array([0, 0, 0, 1, 0x40, 0x01]);
  const m = upMessage(UP_KIND.VIDEO, { seq: 7, timestampUs: 1730730000123456, durationUs: 40000, key: true, codec: 'h265' }, payload);
  assert.equal(m.byteLength, UP_HEADER + payload.length);
  assert.deepEqual([...m.subarray(0, 8)], [1, 16, 0, 1, 32, 0, 2, 0]);
  const h = parseUpHeader(m);
  assert.equal(h.version, 1);
  assert.equal(h.kind, 16);
  assert.equal(h.key, true);
  assert.equal(h.headerLength, 32);
  assert.equal(h.codecId, 2);
  assert.equal(h.seq, 7);
  assert.equal(h.timestampUs, 1730730000123456);
  assert.equal(h.durationUs, 40000);
  assert.deepEqual([...h.payload], [...payload]);
  const dv = new DataView(m.buffer);
  assert.equal(dv.getUint32(12, true), 0, 'reserved');
  assert.equal(dv.getUint32(28, true), 0, 'reserved');
  // audio: no key flag, Opus id 19; an unknown codec is 0 (= as declared)
  const a = parseUpHeader(upMessage(UP_KIND.AUDIO, { seq: 0xffffffff, timestampUs: 5, codec: 'opus' }, new Uint8Array([0xfc])));
  assert.deepEqual([a.kind, a.key, a.codecId, a.seq, a.durationUs], [17, false, 19, 0xffffffff, 0]);
  assert.equal(parseUpHeader(upMessage(UP_KIND.AUDIO, { seq: 1, timestampUs: 1, codec: 'x' }, new Uint8Array(0))).codecId, 0);
});

test('uplink sequence numbers count per kind and wrap at 2^32', () => {
  const s = new UpSeq();
  assert.deepEqual([s.next(UP_KIND.VIDEO), s.next(UP_KIND.VIDEO), s.next(UP_KIND.AUDIO)], [0, 1, 0]);
  s.v = 0xffffffff;
  assert.deepEqual([s.next(UP_KIND.VIDEO), s.next(UP_KIND.VIDEO)], [0xffffffff, 0]);
});

test('tx.stream: codecs, base64 descriptions, Opus defaults', () => {
  assert.equal(toBase64(null), null);
  assert.equal(toBase64(new Uint8Array(0)), null);
  assert.equal(toBase64(new Uint8Array([1, 2, 3, 250])), 'AQID+g==');
  assert.equal(toBase64(new Uint8Array([9, 1, 2, 3]).subarray(1)), 'AQID');
  assert.deepEqual(streamDecl({ video: { codec: 'h265' }, audio: { codec: 'opus', channels: 1 } }), {
    type: 'tx.stream', video: { codec: 'h265', description: null }, audio: { codec: 'opus', sample_rate: 48000, channels: 1, description: null },
  });
  assert.deepEqual(streamDecl({ video: { codec: 'av1', description: new Uint8Array([0x81]) }, audio: null }), { type: 'tx.stream', video: { codec: 'av1', description: 'gQ==' } });
});

test('transmit frequency checks: band, NCO offset, attenuation (api.md 7.2)', () => {
  const lim = { band_min_hz: 2401.5e6, band_max_hz: 2409.5e6, atten_max_db: 89.75 };
  const ok = checkTxConfig({ freq_hz: 2405.5e6, offset_hz: 1e6, sym_rate: 333000, rolloff: 0.35, atten_db: 30 }, lim);
  assert.equal(ok.ok, true);
  assert.equal(ok.txLo, 2404.5e6);
  assert.equal(ok.occupied, 333000 * 1.35);
  // 2 MS/s at the band edge: 2.7 MHz wide, centre 2402.85 fits exactly, 2402.8 does not
  assert.equal(checkTxConfig({ freq_hz: 2402.85e6, offset_hz: 0, sym_rate: 2e6, rolloff: 0.35 }, lim).ok, true);
  const out = checkTxConfig({ freq_hz: 2402.8e6, offset_hz: 0, sym_rate: 2e6, rolloff: 0.35 }, lim);
  assert.equal(out.ok, false);
  assert.match(out.errors[0], /outside the band/);
  // |offset| + half the signal within 0.45 x 12 MS/s = 5.4 MHz
  assert.equal(checkTxConfig({ freq_hz: 2405.5e6, offset_hz: 4.05e6, sym_rate: 2e6, rolloff: 0.35 }, lim).ok, true);
  assert.match(checkTxConfig({ freq_hz: 2405.5e6, offset_hz: -4.1e6, sym_rate: 2e6, rolloff: 0.35 }, lim).errors[0], /offset/);
  assert.match(checkTxConfig({ freq_hz: 2405.5e6, offset_hz: 0, sym_rate: 333000, rolloff: 0.35, atten_db: 95 }, lim).errors[0], /attenuation/);
  assert.equal(checkTxConfig({ freq_hz: NaN, offset_hz: 0, sym_rate: 333000, rolloff: 0.35 }, lim).ok, false);
  assert.equal(downlinkOfUplink(2405.5e6), 10495e6);
  assert.equal(occupiedHz(1e6, 0.2), 1.2e6);
});

const PLAN_333 = { video_bps: 338944, audio_bps: 24000, ts_capacity_bps: 440751,
  recommended: { width: 640, height: 360, fps: 20, keyint_s: 2, keyint_frames: 40, opus_bps: 24000, opus_frame_ms: 40 } };

test('encoder settings: the plan\'s recommendation, the user\'s overrides, the rate scale', () => {
  assert.deepEqual(encoderSettings(PLAN_333), { width: 640, height: 360, fps: 20, keyintFrames: 40, keyintS: 2, videoBps: 338944, audioBps: 24000, opusFrameMs: 40 });
  const s = encoderSettings(PLAN_333, { resolution: '426x240', fps: 15, keyintS: 1, rateScale: 0.8 });
  assert.deepEqual([s.width, s.height, s.fps, s.keyintFrames, s.videoBps], [426, 240, 15, 15, Math.floor(338944 * 0.8)]);
  assert.equal(encoderSettings(PLAN_333, { resolution: 'auto', fps: 'auto', keyintS: 'auto' }).keyintFrames, 40);
  assert.equal(encoderSettings(null).width, 640, 'no plan yet: defaults');
  assert.equal(encoderSettings({ video_bps: 1000 }).videoBps, 8000, 'never below 8 kbit/s');
  assert.deepEqual(snapResolution(1000, 600), [960, 540]);
  assert.deepEqual(snapResolution(100, 50), [320, 180]);
});

test('codec strings and encoder configs: H.264 level from the picture, annexb, realtime CBR', () => {
  assert.equal(h264Level(640, 360, 20), 0x1e);     // 920 MBs x 20 = 18400/s: level 3
  assert.equal(h264Level(1280, 720, 25), 0x1f);    // 3600 MBs x 25 = 90000/s: 3.1
  assert.equal(h264Level(1280, 720, 60), 0x20);    // 216000/s: 3.2
  assert.deepEqual(videoCodecStrings('h264', 1280, 720, 25), ['avc1.64001F', 'avc1.4D001F', 'avc1.42E01F']);
  assert.ok(videoCodecStrings('h265').every((c) => /^(hev1|hvc1)\./.test(c)));
  assert.ok(videoCodecStrings('av1').every((c) => c.startsWith('av01.0.')));
  assert.deepEqual(videoCodecStrings('vp8'), []);
  const s = encoderSettings(PLAN_333);
  const v = videoEncoderConfig('h265', 'hev1.1.6.L120.B0', s);
  assert.deepEqual(v, { codec: 'hev1.1.6.L120.B0', width: 640, height: 360, bitrate: 338944, framerate: 20, latencyMode: 'realtime',
    bitrateMode: 'constant', hardwareAcceleration: 'no-preference', hevc: { format: 'annexb' } });
  assert.deepEqual(videoEncoderConfig('h264', 'avc1.64001E', s).avc, { format: 'annexb' });
  assert.equal(videoEncoderConfig('av1', 'av01.0.08M.08', s).avc, undefined);
  assert.deepEqual(audioEncoderConfig('opus', s, 1), { codec: 'opus', sampleRate: 48000, numberOfChannels: 1, bitrate: 24000, bitrateMode: 'constant', opus: { frameDuration: 40000, application: 'audio' } });
  assert.deepEqual(audioEncoderConfig('aac', s, 2).aac, { format: 'adts' });
});

test('rate control: follows the target, backs off on station drops / a full queue / encoder overshoot, recovers slowly', () => {
  const rc = new RateController({ minIntervalS: 2 });
  assert.equal(rc.update(null, 0), null, 'no target yet');
  rc.setTarget(300000);
  assert.equal(rc.update(null, 0), 300000, 'first: the target');
  assert.equal(rc.update(null, 1), null, 'unchanged');
  const st = (dropped, q = 10) => ({ mux: { queue_ms: q, queue_max_ms: 600 }, uplink: { video_dropped: dropped, video_skipped: 0 } });
  rc.update(st(0), 2);
  const r = rc.update(st(3), 2.5);                  // drops: at once, despite the interval
  assert.equal(r, Math.round(300000 * 0.85));
  assert.match(rc.reason, /dropped/);
  const skipping = { ...st(3), uplink: { video_dropped: 3, video_skipped: 40 } };
  rc.update(skipping, 2.6);
  assert.ok(rc.factor >= 0.85, 'the P frames skipped after the drop do not count as more drops');
  assert.equal(rc.update(st(3, 400), 3), null, 'queue over half full: lower, but not before the interval');
  assert.ok(rc.update(st(3, 400), 5) < r);
  // one frame of swing does not count (the muxer takes a frame at a time)
  const rc3 = new RateController();
  rc3.setTarget(20000);
  rc3.update(null, 0);
  for (let t = 1; t < 30; t++) rc3.update({ mux: { queue_ms: 1300, queue_max_ms: 2371 }, frames: { frame_ms: 1000 }, uplink: { video_dropped: 0, video_skipped: 0 } }, t);
  assert.equal(rc3.factor, 1);
  // recovery: +2 % per step while the queue is short, reconfigured in >= 4 % steps
  let last = rc.current, t = 5;
  for (let i = 0; i < 60; i++) { t += 1; const x = rc.update(st(3, 10), t); if (x) { assert.ok(x > last); last = x; } }
  assert.equal(rc.current, 300000);
  assert.equal(rc.reason, '');
  // an encoder above its target (measured over the window)
  const rc2 = new RateController({ window: 2 });
  rc2.setTarget(100000);
  rc2.update(null, 0);
  for (let i = 0; i <= 40; i++) rc2.noteOutput(1000, i * 0.05);   // 2 s of 1000 B every 50 ms: 160 kbit/s
  assert.ok(rc2.outputBps(2) > 150000);
  const r2 = rc2.update(null, 2.1);
  assert.ok(r2 < 100000 * 0.9, `${r2}`);
  assert.match(rc2.reason, /encoder above target/);
  // still above at the lowest rate: thin the frame rate (every 2nd, then 4th frame), back when far below
  const rc4 = new RateController({ window: 1, minIntervalS: 0 });
  rc4.setTarget(20000);
  let t4 = 0;
  const feed = (bps, secs) => { for (let i = 0; i < secs * 10; i++) { t4 += 0.1; rc4.noteOutput(bps / 80, t4); if (i % 10 === 9) rc4.update(null, t4); } };
  feed(40000, 12);
  assert.equal(rc4.factor, rc4.floor);
  assert.ok(rc4.skip >= 2, `skip ${rc4.skip}`);
  assert.match(rc4.reason, /cannot reach the rate/);
  feed(5000, 30);
  assert.equal(rc4.skip, 1);
  // a new target from the daemon (tx.rate)
  rc2.setTarget(200000);
  assert.ok(rc2.update(null, 10) > 100000);
});

test('audio time stamps: smooth on the sample count, follow the earliest arrival, rebase after a jump', () => {
  const c = new StampClock({ sampleRate: 48000 });
  const blockUs = (512 / 48000) * 1e6;
  // arrivals 2 ms after each block's end with +-1.5 ms jitter
  const t0 = 1e9;
  const stamps = [];
  for (let i = 0; i < 400; i++) stamps.push(c.stamp(512, t0 + (i + 1) * blockUs + 2000 + (i % 3 - 1) * 1500));
  for (let i = 1; i < stamps.length; i++) assert.ok(Math.abs(stamps[i] - stamps[i - 1] - blockUs) < 1600, `step ${i}`);
  // the timeline stays near the true capture times (within the delivery delay)
  assert.ok(Math.abs(stamps[399] - (t0 + 399 * blockUs)) < 6000, `${stamps[399] - (t0 + 399 * blockUs)}`);
  // a device clock 0.1 % slow against the page clock: corrected (the stamps do not fall behind)
  const d = new StampClock({ sampleRate: 48000 });
  let last = 0;
  for (let i = 0; i < 5000; i++) last = d.stamp(512, t0 + (i + 1) * blockUs * 1.001);
  assert.ok(Math.abs(last - t0 - 4999 * blockUs * 1.001) < 15000, `${last - t0 - 4999 * blockUs * 1.001}`);
  // the tab slept for 2 s: rebased, not stretched
  const e = new StampClock();
  e.stamp(512, t0);
  const after = e.stamp(512, t0 + 2e6);
  assert.equal(e.rebases, 1);
  assert.ok(Math.abs(after - (t0 + 2e6 - blockUs)) < 1);
});

test('clock code: drawn cells read back, also scaled and noisy; the check rejects garbage', () => {
  const draw = (v, w, h, noise = 0) => {
    const L = codeLayout(w, h), cells = codeCells(v);
    return (x, y) => {
      const i = Math.floor((x - L.x0) / L.cell);
      const inside = y >= L.y && y < L.y + L.height && i >= 0 && i < L.cells;
      const base = inside ? (cells[i] ? 235 : 16) : 40;
      return base + noise * Math.sin(x * 7.3 + y);
    };
  };
  for (const [w, h] of [[640, 360], [320, 180], [1280, 720], [426, 240]]) {
    for (const v of [0, 1, 12345, CODE_MOD - 1, 987654]) assert.equal(readCode(draw(v, w, h, 30), w, h), v % CODE_MOD, `${w}x${h} ${v}`);
  }
  assert.equal(codeCells(5).length, 26);
  assert.deepEqual(codeCells(5).slice(0, 2), [1, 0], 'marker');
  // a flat picture, or one flipped bit, gives null
  assert.equal(readCode(() => 128, 640, 360), null);
  const v = 4242;
  const good = draw(v, 640, 360);
  const L = codeLayout(640, 360);
  const flipped = (x, y) => (Math.floor((x - L.x0) / L.cell) === 10 ? 251 - good(x, y) : good(x, y));
  assert.equal(readCode(flipped, 640, 360), null);
  // latency from the code, across the 2^20 ms wrap
  assert.equal(codeLatency(1000, 1250), 250);
  assert.equal(codeLatency(CODE_MOD - 100, CODE_MOD * 3 + 150), 250);
  const st = new LatencyStats(5);
  for (const x of [300, 100, 200, 500, 400, 250]) st.add(x);
  st.miss();
  assert.deepEqual(st.summary(), { median: 250, p90: 500, min: 100, max: 500, last: 250, count: 6, misses: 1 });
});

test('arm summary: the confirmation rows, the band check, the watchdog texts', () => {
  const summary = { freq_hz: 2405.5e6, tx_lo_hz: 2404.5e6, offset_hz: 1e6, sym_rate: 333333.333, modcod: 'qpsk2/3', pilots: false, rolloff: 0.35,
    atten_db: 30, carrier_only: false, callsign: 'M0XYZ', timeout_s: 900, heartbeat_s: 3, occupied_hz: 450000 };
  const rows = armSummaryRows(summary, { band_min_hz: 2401.5e6, band_max_hz: 2409.5e6 });
  const get = (k) => rows.find((r) => r[0] === k);
  assert.equal(get('Uplink carrier')[1], '2405.5000 MHz');
  assert.equal(get('Downlink (QO-100)')[1], '10495.0000 MHz');
  assert.equal(get('TX LO')[1], '2404.5000 MHz (NCO offset +1.000 MHz)');
  assert.equal(get('Symbol rate')[1], '333.33 kS/s');
  assert.equal(get('MODCOD')[1], 'QPSK 2/3, roll-off 0.35');
  assert.equal(get('Attenuation')[1], '30 dB');
  assert.equal(get('Band')[1], '2401.500 .. 2409.500 MHz');
  assert.equal(get('Band')[2], '');
  const outside = armSummaryRows({ ...summary, freq_hz: 2401.6e6 }, { band_min_hz: 2401.5e6, band_max_hz: 2409.5e6 });
  assert.equal(outside.find((r) => r[0] === 'Band')[2], 'tx');
  assert.equal(armSummaryRows({ ...summary, atten_db: 3 }).find((r) => r[0] === 'Attenuation')[2], 'warn');
  assert.match(reasonText('heartbeat'), /heartbeat/);
  assert.equal(reasonText('released'), 'released');
  assert.equal(isAlarmReason('heartbeat'), true);
  assert.equal(isAlarmReason('off'), false);
  assert.equal(isAlarmReason('released'), false);
});

test('glass-to-air estimate and rx0 settings for watching the own signal', () => {
  assert.equal(glassToAirMs({ encodeMs: 20, rttMs: 14, daemonToAirMs: 115, auBytes: 5000, capacityBps: 1322253 }), 20 + 7 + 115 + (5000 * 8 / 1322253) * 1000);
  assert.equal(glassToAirMs({ encodeMs: null, daemonToAirMs: 100 }), null);
  const c = { freq_hz: 2405.5e6, offset_hz: 1.25e6, sym_rate: 125000, modcod: 'qpsk1/2', pilots: false, rolloff: 0.35, gold: 0 };
  assert.deepEqual(rxForTx(c, { hardware: 'sim' }).patch, { sym_rate: 125000, modcod: 'qpsk1/2', pilots: false, short: false, rolloff: 0.35, gold: 0, offset_hz: 1250000 });
  // via QO-100: downlink 10495 MHz, LNB 9750 -> IF 745 MHz, RX LO 744.5 -> +500 kHz
  const q = rxForTx(c, { hardware: 'board', rxLoHz: 744.5e6, lnbLo: 9750e6 });
  assert.equal(q.loop, false);
  assert.equal(q.patch.offset_hz, 500000);
  assert.equal(rxForTx(c, { hardware: 'board', loopback: true }).patch.offset_hz, 1250000);
  // a cable TX -> attenuator -> RX: the uplink frequency from the RX LO (RX LO at 2405.0 MHz -> +500 kHz)
  const k = rxForTx(c, { hardware: 'board', rxLoHz: 2405e6, loopback: true, cable: true });
  assert.equal(k.cable, true);
  assert.equal(k.loop, false);
  assert.equal(k.patch.offset_hz, 500000);
  // the LOs as read back: equal ones (both 2 Hz below the setting) give the TX offset exactly
  assert.equal(rxForTx(c, { hardware: 'board', rxLoHz: 2404249998, txLoHz: 2404249998, cable: true }).patch.offset_hz, 1250000);
  assert.equal(rxForTx(c, { hardware: 'board', rxLoHz: 2404249998, cable: true }).patch.offset_hz, 1250002);
});

test('rx0 path: Auto follows the reported AD9363 loopback (tx.status, then /api/radio), the override wins', () => {
  // protocol 1.4: tx.status.loopback / radio.loopback
  assert.equal(rxPathIsLoopback('auto', { status: { loopback: 'digital' }, hardware: 'board' }), true);
  assert.equal(rxPathIsLoopback('auto', { status: { loopback: 'off' }, radio: { loopback: 'digital' }, hardware: 'sim' }), false, 'tx.status first');
  assert.equal(rxPathIsLoopback('auto', { status: { loopback: null }, radio: { loopback: 'digital' }, hardware: 'board' }), true);
  assert.equal(rxPathIsLoopback('auto', { radio: { loopback: 'rx_to_tx' }, hardware: 'board' }), false);
  // an older daemon: loopback only in --sim
  assert.equal(rxPathIsLoopback('auto', { status: {}, radio: {}, hardware: 'sim' }), true);
  assert.equal(rxPathIsLoopback('auto', { hardware: 'board' }), false);
  assert.equal(rxPathIsLoopback('loopback', { status: { loopback: 'off' } }), true);
  assert.equal(rxPathIsLoopback('qo100', { status: { loopback: 'digital' } }), false);
});

test('arm: the band from the tx.armed summary, the countdown from tx.status', () => {
  const summary = { freq_hz: 2402.0e6, sym_rate: 333333.333, rolloff: 0.35, occupied_hz: 450000, band_min_hz: 2402.0e6, band_max_hz: 2403.0e6 };
  // the summary's band (1.4) wins over the slot's limits
  const rows = armSummaryRows(summary, { band_min_hz: 2401.5e6, band_max_hz: 2409.5e6 });
  const band = rows.find((r) => r[0] === 'Band');
  assert.equal(band[1], '2402.000 .. 2403.000 MHz — OUTSIDE');
  assert.equal(band[2], 'tx');
  const { band_min_hz, band_max_hz, ...old } = summary;
  assert.equal(armSummaryRows(old, { band_min_hz: 2401.5e6, band_max_hz: 2409.5e6 }).find((r) => r[0] === 'Band')[2], '', 'a 1.3 summary: the limits');
  assert.equal(band_min_hz < band_max_hz, true);
  // the daemon's countdown less the status's age, else the local estimate
  assert.equal(armSecondsLeft({ state: 'armed', arm_expires_in_s: 100, _rx: 1000 }, { expiresAt: 50000 }, 3000), 98);
  assert.equal(armSecondsLeft({ state: 'armed', arm_expires_in_s: 1, _rx: 0 }, null, 5000), 0);
  assert.equal(armSecondsLeft({ state: 'armed' }, { expiresAt: 61000 }, 1000), 60, 'a 1.3 status: the local estimate');
  assert.equal(armSecondsLeft({ state: 'off', arm_expires_in_s: null }, { expiresAt: 31000 }, 1000), 30, 'the status before arming');
  assert.equal(armSecondsLeft({ state: 'on_air', arm_expires_in_s: null }, null, 0), null);
});

test('plan query string', () => {
  assert.equal(planQuery({}), '');
  assert.equal(planQuery({ sym_rate: 125000, modcod: 'qpsk1/2', pilots: false, audio_codec: 'opus', x: null }), '?sym_rate=125000&modcod=qpsk1%2F2&pilots=false&audio_codec=opus');
});

class FakeWs {
  static last = null;
  constructor(url) { this.url = String(url); this.readyState = 0; this.sent = []; this.bufferedAmount = 0; FakeWs.last = this; }
  send(d) { this.sent.push(d); }
  close() { this.readyState = 3; this.onclose?.({ code: 1000 }); }
  open() { this.readyState = 1; this.onopen?.(); }
  recv(m) { this.onmessage?.({ data: JSON.stringify(m) }); }
}

test('TxLink: hello, requests answered by request_id, errors by id, heartbeats, close rejects what is pending', async () => {
  const link = new TxLink({ url: 'http://station:8080/ws/tx', WebSocketImpl: FakeWs, heartbeatMs: 20, reconnect: false });
  const states = [];
  link.addEventListener('link', (e) => states.push(e.detail.state));
  const got = { status: 0, keyframe: 0, rate: null };
  link.addEventListener('status', () => got.status++);
  link.addEventListener('keyframe', () => got.keyframe++);
  link.addEventListener('rate', (e) => { got.rate = e.detail; });
  link.connect();
  const ws = FakeWs.last;
  assert.equal(ws.url, 'ws://station:8080/ws/tx');
  await assert.rejects(link.request('tx.arm'), /not connected/);
  ws.open();
  ws.recv({ type: 'tx.hello', protocol: 1, protocol_minor: 2, client: 9, slot: { state: 'off' } });
  assert.equal(link.isOpen, true);
  assert.deepEqual(states, ['connecting', 'open']);
  const arm = link.request('tx.arm', { force: true });
  const sent = JSON.parse(ws.sent.at(-1));
  assert.deepEqual(sent, { force: true, type: 'tx.arm', id: 1 });
  ws.recv({ type: 'tx.status', state: 'armed' });
  ws.recv({ type: 'tx.armed', request: 'tx.arm', request_id: 1, nonce: 'abc', summary: {} });
  assert.equal((await arm).nonce, 'abc');
  const onAir = link.request('tx.on_air', { confirm: 'bad' });
  ws.recv({ type: 'error', code: 'not_confirmed', message: 'wrong nonce', request: 'tx.on_air', id: 2 });
  await assert.rejects(onAir, (e) => e.code === 'not_confirmed' && /wrong nonce/.test(e.message));
  ws.recv({ type: 'tx.keyframe', slot: 0 });
  ws.recv({ type: 'tx.rate', video_bps: 100 });
  assert.deepEqual([got.status, got.keyframe, got.rate.video_bps], [1, 1, 100]);
  link.startHeartbeat();
  await new Promise((r) => setTimeout(r, 70));
  link.stopHeartbeat();
  const beats = ws.sent.filter((s) => typeof s === 'string' && JSON.parse(s).type === 'tx.heartbeat').length;
  assert.ok(beats >= 3, `${beats} heartbeats`);
  link.sendBinary(new Uint8Array(40));
  assert.equal(link.stats.sentBytes, 40);
  const pending = link.request('tx.release');
  ws.close();
  await assert.rejects(pending, (e) => e.code === 'disconnected');
  assert.equal(link.isOpen, false);
  assert.equal(states.at(-1), 'closed');
});

test('TX output: dBm only with a calibration, else relative to full scale (api.md 7.8)', () => {
  const p = { atten_db: 30, level_dbfs: -3, rel_db: -33, calibrated: false, cal_dbm_0dbfs: null, dbm: null, note: null };
  assert.deepEqual(powerAt(p, 30), { rel: -33, dbm: null });
  assert.match(powerText(p), /^-33\.0 dB re full scale .*not calibrated/);
  assert.doesNotMatch(powerText(p), /dBm/);
  const c = { ...p, calibrated: true, cal_dbm_0dbfs: 8, note: 'SMA' };
  assert.equal(powerAt(c, 10).dbm, -5);
  assert.equal(powerText(c), '≈ -25.0 dBm (SMA)');
  assert.equal(powerText(null), '—');
  const rows = armSummaryRows({ freq_hz: 2405.5e6, sym_rate: 1e6, atten_db: 30, power: c });
  assert.equal(rows.find((r) => r[0] === 'Output')[1], '≈ -25.0 dBm (SMA)');
});

test('key-frame budget line: mode, budget, measurement, the next transmission', () => {
  const k = { mode: 'auto', source: 'default', frames: 14, ms: 511.3, delay_ms: 692.1, next: { source: 'measured', frames: 4.8, ms: 175.2 },
    measured: { ratio: 4.01, fps: 25, samples: 4, key_frames: 9 } };
  const t = keyframeText(k);
  assert.match(t, /^auto · 511 ms \(14 frames, start value\) · delay 692 ms/);
  assert.match(t, /key frames 4\.01× the others at 25 fps \(4 GOPs\)/);
  assert.match(t, /next transmission 175 ms/);
  assert.equal(keyframeText({ ...k, measured: { ratio: null, key_frames: 1 }, next: { ms: 511.3 } }).endsWith('measuring…'), true);
  assert.equal(keyframeText(null), '—');
});
