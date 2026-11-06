import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { Mp2Decoder } from '../../src/media/mp2.js';
import { parseMpegAudio } from '../../src/media/codecs.js';
import { AudioFrameDecoder, audioSupport } from '../../src/media/audio-decoder.js';

function fixture(rate = 48000, channels = 2) {
  const dir = mkdtempSync(join(tmpdir(), 'plutosat-mp2-'));
  try {
    const file = join(dir, 'audio.mp2');
    const expression = channels === 1 ? '0.12*sin(2*PI*440*t)+0.04*sin(2*PI*1321*t)'
      : '0.12*sin(2*PI*440*t)+0.04*sin(2*PI*1321*t)|0.08*sin(2*PI*997*t)+0.03*sin(2*PI*3001*t)';
    execFileSync('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', `aevalsrc=${expression}:s=${rate}`,
      '-t', '0.24', '-c:a', 'mp2', '-b:a', rate < 32000 ? '64k' : '128k', '-f', 'mp2', file]);
    const bytes = readFileSync(file);
    const raw = execFileSync('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-i', file, '-f', 'f32le', '-']);
    const reference = new Float32Array(raw.buffer.slice(raw.byteOffset, raw.byteOffset + raw.byteLength));
    const frames = [];
    for (let at = 0; at < bytes.length;) {
      const h = parseMpegAudio(bytes, at);
      assert.ok(h);
      frames.push(bytes.subarray(at, at + h.frameLength));
      at += h.frameLength;
    }
    return { frames, reference, rate, channels };
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

for (const rate of [48000, 44100, 32000, 24000, 22050, 16000]) {
  for (const channels of [1, 2]) {
    test(`software MP2 matches ffmpeg: ${rate} Hz, ${channels} channel(s)`, () => {
      const { frames, reference } = fixture(rate, channels), dec = new Mp2Decoder();
      let sample = 0, error = 0, energy = 0;
      for (const bytes of frames) {
        const timestamp = 7000000 + Math.round(sample * 1e6 / rate);
        const out = dec.decode(bytes, timestamp);
        assert.equal(out.timestamp, timestamp);
        assert.equal(out.sampleRate, rate);
        assert.equal(out.numberOfChannels, channels);
        assert.equal(out.numberOfFrames, 1152);
        for (let i = 0; i < 1152; i++) for (let ch = 0; ch < channels; ch++) {
          const expected = reference[(sample + i) * channels + ch], actual = out.planes[ch][i];
          assert.ok(Number.isFinite(actual));
          error += (actual - expected) ** 2; energy += expected ** 2;
        }
        sample += 1152;
      }
      assert.equal(sample * channels, reference.length);
      const snr = 10 * Math.log10(energy / error);
      assert.ok(snr > 65, `PCM SNR ${snr.toFixed(1)} dB`);
    });
  }
}

test('MP2 reset, format change and malformed inputs do not leak synthesis state', () => {
  const a = fixture(), b = fixture(22050, 1), d = new Mp2Decoder();
  const first = d.decode(a.frames[0], 100);
  for (const frame of a.frames.slice(1)) d.decode(frame, 200);
  d.reset();
  assert.deepEqual(d.decode(a.frames[0], 300).planes, first.planes);
  assert.deepEqual(d.decode(b.frames[0], 400).planes, new Mp2Decoder().decode(b.frames[0], 400).planes);
  assert.throws(() => d.decode(a.frames[0].subarray(0, 20), 500), /complete frame/);
  const mp3 = Uint8Array.from(a.frames[0]); mp3[1] = (mp3[1] & ~6) | 2;
  assert.throws(() => d.decode(mp3, 500), /Layer II/);
  const broken = new Uint8Array(a.frames[0].length).fill(255);
  broken.set(a.frames[0].subarray(0, 4));
  assert.throws(() => d.decode(broken, 500));
  assert.deepEqual(d.decode(a.frames[0], 600).planes, first.planes);
});

test('native MP2 is preferred, unsupported MP2 falls back, MP3 never uses Layer II', async () => {
  const saved = globalThis.AudioDecoder;
  try {
    globalThis.AudioDecoder = class { static async isConfigSupported() { return { supported: true }; } };
    assert.equal((await audioSupport({ codec: 'mp4a.6B', layer: 2 })).backend, 'webcodecs');
    globalThis.AudioDecoder = class { static async isConfigSupported() { return { supported: false }; } };
    assert.equal((await audioSupport({ codec: 'mp4a.6B', layer: 2 })).backend, 'software');
    assert.equal((await audioSupport({ codec: 'mp3', layer: 3 })).supported, false);
    globalThis.AudioDecoder = undefined;
    assert.equal((await audioSupport({ codec: 'mp4a.69', layer: 2 })).backend, 'software');
    assert.equal((await audioSupport({ codec: 'opus' })).supported, false);
    const outputs = [], decoder = new AudioFrameDecoder({ output: x => outputs.push(x), error: e => { throw e; } });
    decoder.configure({ codec: 'mp4a.6B', layer: 2, sampleRate: 48000, numberOfChannels: 2 });
    assert.equal(decoder.backend, 'software');
    const data = fixture().frames[0];
    decoder.decode({ data, timestamp: 12345 });
    assert.equal(outputs[0].timestamp, 12345);
    assert.equal(outputs[0].numberOfChannels, 2);
    const plane = new Float32Array(1152); outputs[0].copyTo(plane, { planeIndex: 0 });
    assert.deepEqual(plane, outputs[0].planes[0]);
    decoder.reset(); decoder.configure({ codec: 'mp4a.6B', layer: 2 }, 'software');
    decoder.decode({ data, timestamp: 23456 });
    assert.deepEqual(outputs[1].planes, outputs[0].planes);
    decoder.close(); assert.equal(decoder.state, 'closed');
    assert.throws(() => decoder.decode({ data, timestamp: 34567 }), /not configured/);
  } finally { globalThis.AudioDecoder = saved; }
});

test('native output is used until rejection; async unsupported replays MP2, reset rejects stale output', () => {
  const saved = { AudioDecoder: globalThis.AudioDecoder, EncodedAudioChunk: globalThis.EncodedAudioChunk };
  const instances = [], outputs = [], errors = [];
  try {
    globalThis.EncodedAudioChunk = class { constructor(data) { Object.assign(this, data); } };
    globalThis.AudioDecoder = class {
      constructor(callbacks) { this.callbacks = callbacks; this.decodeQueueSize = 0; instances.push(this); }
      configure(cfg) { this.config = cfg; }
      decode(chunk) { this.chunk = chunk; }
      close() { this.closed = true; }
    };
    const decoder = new AudioFrameDecoder({ output: data => outputs.push(data), error: e => errors.push(e) });
    decoder.configure({ codec: 'mp4a.6B', layer: 2, mpegVersion: 1, sampleRate: 48000, numberOfChannels: 2 });
    assert.equal(decoder.backend, 'webcodecs');
    assert.ok(!('layer' in instances[0].config));
    assert.ok(!('mpegVersion' in instances[0].config));
    const data = fixture().frames[0];
    decoder.decode({ data, timestamp: 12345 });
    assert.equal(instances[0].chunk.timestamp, 12345);
    assert.equal(outputs.length, 0);
    instances[0].callbacks.error(new DOMException('MP2 unavailable', 'NotSupportedError'));
    assert.equal(decoder.backend, 'software');
    assert.equal(outputs.length, 1);
    assert.equal(outputs[0].timestamp, 12345);
    decoder.reset();
    let staleClosed = false;
    instances[0].callbacks.output({ timestamp: 999, close() { staleClosed = true; } });
    assert.equal(staleClosed, true);
    assert.equal(outputs.length, 1);
    decoder.configure({ codec: 'mp3', layer: 3 }, 'software');
    assert.equal(decoder.backend, 'webcodecs', 'MP3 ignores Layer II software hint');
    assert.deepEqual(errors, []);
  } finally { Object.assign(globalThis, saved); }
});
