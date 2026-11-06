// Whole MPEG-1/2 Layer II frames to Float32 PCM. Synthesis state survives
// between frames and is reset on format changes or malformed input.
import { parseMpegAudio } from './codecs.js';
import { MP2 } from './vendor/mp2-core.js';

class FrameBits {
  constructor(bytes) { this.bytes = bytes; this.index = 0; }
  skip(n) {
    if (n < 0 || this.index + n > this.bytes.length * 8) throw new Error('Truncated MP2 frame');
    this.index += n;
  }
  read(n) {
    if (n < 0 || n > 24 || this.index + n > this.bytes.length * 8) throw new Error('Truncated MP2 samples');
    let value = 0;
    while (n) {
      const offset = this.index & 7, take = Math.min(n, 8 - offset);
      value = (value << take) | ((this.bytes[this.index >> 3] >> (8 - offset - take)) & ((1 << take) - 1));
      this.index += take; n -= take;
    }
    return value;
  }
}

export class Mp2Decoder {
  constructor() { this.reset(); }
  reset() { this.core = null; this.format = ''; }
  decode(payload, timestamp) {
    try {
      const h = parseMpegAudio(payload);
      if (!h || h.layer !== 2 || ![1, 2].includes(h.version)) throw new Error('Software audio requires MPEG-1/2 Layer II');
      if (payload.length !== h.frameLength) throw new Error('MP2 message must contain one complete frame');
      const format = `${h.sampleRate}/${h.channels}`;
      if (!this.core || format !== this.format) { this.core = new MP2(); this.format = format; }
      const core = this.core;
      core.bits = new FrameBits(payload);
      try {
        if (core.decodeFrame(core.left, core.right) !== h.frameLength) throw new Error('Invalid MP2 frame');
        const planes = [core.left.slice()];
        if (h.channels === 2) planes.push(core.right.slice());
        return { planes, sampleRate: h.sampleRate, timestamp, numberOfFrames: 1152, numberOfChannels: h.channels };
      } finally { core.bits = null; }
    } catch (err) { this.reset(); throw err; }
  }
}
