// Make short DATV-like test transport streams with ffmpeg for plutosatd --sim
// (hardware.sim_ts). 640x360, 25 fps, 1 s GOP, ~400 kbit/s mux rate (fits the
// simulated 333 kS/s QPSK 2/3 channel).
//
//   node tools/make-test-ts.mjs [outdir]      -> av1_opus.ts av1_mp2.ts h264_aac.ts h265_mp2.ts
//
// AV1 (SVT-AV1) is capped CRF: about 210 kbit/s on average, at most 250 kbit/s
// in any second, a key frame every second. SVT-AV1 2.x refuses a maximum
// bitrate with a target bitrate (VBR: "Max Bitrate only supported with CRF
// mode"); an SVT-AV1 without capped CRF gets the earlier capped VBR instead.
// av1_mp2.ts is the fixture of test/e2e/mp2.mjs (MPEG-1 Layer II audio).
//
// ffmpeg 6.x writes AV1 in TS as a private stream without the 'AV01'
// registration descriptor; this script adds it to the PMT so demultiplexers
// (plutosatd) recognise the stream.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';

const out = process.argv[2] ?? 'test-ts';
mkdirSync(out, { recursive: true });

const common = ['-hide_banner', '-loglevel', 'error', '-y', '-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=25'];
// AV1 rate control: capped CRF first, the capped VBR of older SVT-AV1 versions second
const AV1 = [
  ['-c:v', 'libsvtav1', '-preset', '10', '-g', '25', '-crf', '50', '-maxrate', '250k', '-bufsize', '250k', '-pix_fmt', 'yuv420p'],
  ['-c:v', 'libsvtav1', '-preset', '10', '-g', '25', '-b:v', '200k', '-maxrate', '250k', '-bufsize', '250k', '-pix_fmt', 'yuv420p'],
];
const streams = {
  'av1_opus.ts': ['-f', 'lavfi', '-i', 'sine=frequency=880:beep_factor=2:sample_rate=48000', '-t', '30',
    AV1, '-c:a', 'libopus', '-b:a', '48k', '-ac', '2', '-metadata', 'service_name=TEST-AV1'],
  'av1_mp2.ts': ['-f', 'lavfi', '-i', 'sine=frequency=550:beep_factor=3:sample_rate=48000', '-t', '30',
    AV1, '-c:a', 'mp2', '-b:a', '96k', '-ac', '2', '-metadata', 'service_name=TEST-AV1-MP2'],
  'h264_aac.ts': ['-f', 'lavfi', '-i', 'sine=frequency=440:beep_factor=4:sample_rate=48000', '-t', '30',
    '-c:v', 'libx264', '-preset', 'veryfast', '-profile:v', 'main', '-g', '25', '-bf', '2', '-b:v', '220k', '-maxrate', '250k', '-bufsize', '250k', '-pix_fmt', 'yuv420p',
    '-c:a', 'aac', '-b:a', '48k', '-ac', '2', '-metadata', 'service_name=TEST-H264'],
  'h265_mp2.ts': ['-f', 'lavfi', '-i', 'sine=frequency=660:beep_factor=3:sample_rate=48000', '-t', '30',
    '-c:v', 'libx265', '-x265-params', 'log-level=error:keyint=25:vbv-maxrate=200:vbv-bufsize=200', '-preset', 'veryfast', '-b:v', '180k', '-pix_fmt', 'yuv420p',
    '-c:a', 'mp2', '-b:a', '96k', '-ac', '2', '-metadata', 'service_name=TEST-H265'],
};

function crc32mpeg(data) {
  let crc = 0xffffffff;
  for (const b of data) {
    crc ^= b << 24;
    for (let k = 0; k < 8; k++) crc = crc & 0x80000000 ? ((crc << 1) ^ 0x04c11db7) >>> 0 : (crc << 1) >>> 0;
  }
  return crc >>> 0;
}

/** Add 'AV01' registration descriptors to descriptor-less stream_type 0x06 PMT entries (single-packet PMTs). */
export function addAv1Registration(d) {
  let pmtPid = null;
  for (let off = 0; off + 188 <= d.length; off += 188) {
    const p = d.subarray(off, off + 188);
    const pid = ((p[1] & 0x1f) << 8) | p[2];
    if (!(p[1] & 0x40)) continue;
    const afc = (p[3] >> 4) & 3;
    const i = 4 + (afc & 2 ? 1 + p[4] : 0);
    const s = i + 1 + p[i];
    if (pid === 0) { pmtPid = ((p[s + 10] & 0x1f) << 8) | p[s + 11]; continue; }
    if (pid !== pmtPid) continue;
    const slen = ((p[s + 1] & 0x0f) << 8) | p[s + 2];
    const body = p.subarray(s, s + 3 + slen - 4);
    const pil = ((body[10] & 0x0f) << 8) | body[11];
    let j = 12 + pil;
    const outB = [...body.subarray(0, j)];
    while (j < body.length) {
      const st = body[j], eil = ((body[j + 3] & 0x0f) << 8) | body[j + 4];
      let desc = [...body.subarray(j + 5, j + 5 + eil)];
      if (st === 0x06 && eil === 0) desc = [0x05, 4, 0x41, 0x56, 0x30, 0x31];   // registration 'AV01'
      outB.push(st, body[j + 1], body[j + 2], 0xf0 | (desc.length >> 8), desc.length & 0xff, ...desc);
      j += 5 + eil;
    }
    const nl = outB.length - 3 + 4;
    outB[1] = (outB[1] & 0xf0) | (nl >> 8); outB[2] = nl & 0xff;
    const c = crc32mpeg(outB);
    outB.push(c >>> 24, (c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    const np = new Uint8Array(188).fill(0xff);
    np.set(p.subarray(0, s));
    np.set(outB.slice(0, 188 - s), s);
    d.set(np, off);
  }
  return d;
}

for (const [name, args] of Object.entries(streams)) {
  const file = join(out, name);
  // an array in the arguments: alternatives, tried in order until ffmpeg accepts one
  const at = args.findIndex(Array.isArray);
  const choices = at < 0 ? [[]] : args[at];
  for (const [i, choice] of choices.entries()) {
    const argv = at < 0 ? args : [...args.slice(0, at), ...choice, ...args.slice(at + 1)];
    const last = i === choices.length - 1;
    try {
      execFileSync('ffmpeg', [...common, ...argv, '-metadata', 'service_provider=PlutoSAT', '-f', 'mpegts', '-muxrate', '400k', file],
        { stdio: last ? 'inherit' : ['ignore', 'inherit', 'pipe'] });
      break;
    } catch (err) {
      if (last) throw err;
      console.warn(`${name}: ffmpeg refused ${choice.join(' ')}, trying the next choice`);
    }
  }
  if (name.startsWith('av1')) writeFileSync(file, addAv1Registration(readFileSync(file)));
  console.log(file);
}
