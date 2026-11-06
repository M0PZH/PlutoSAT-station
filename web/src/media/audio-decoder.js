// Native audio remains the first choice. MPEG-1/2 Layer II has a bundled
// software fallback; other codecs retain WebCodecs' capability checks.
import { Mp2Decoder } from './mp2.js';

const unsupported = err => err?.name === 'NotSupportedError';
const nativeConfig = ({ layer, mpegVersion, ...cfg }) => cfg;
const canSoftware = cfg => cfg.layer === 2 && [1, 2].includes(cfg.mpegVersion ?? 1);

export async function audioSupport(cfg) {
  if (typeof AudioDecoder === 'function') {
    try {
      const result = await AudioDecoder.isConfigSupported(nativeConfig(cfg));
      if (result.supported) return { ...result, backend: 'webcodecs' };
    } catch { /* no native support: consider Layer II below */ }
  }
  return canSoftware(cfg) ? { supported: true, backend: 'software' } : { supported: false, backend: null };
}

function softwareFrame(pcm) {
  return { ...pcm,
    copyTo(destination, { planeIndex }) { destination.set(this.planes[planeIndex]); },
    close() { this.planes = null; },
  };
}

export class AudioFrameDecoder {
  constructor({ output, error }) {
    this.output = output; this.error = error;
    this.state = 'unconfigured'; this.backend = null;
    this.native = null; this.software = null; this.generation = 0;
    this.pending = new Map();
  }
  get decodeQueueSize() { return this.native?.decodeQueueSize ?? 0; }
  configure(config, backend = 'webcodecs') {
    this.reset();
    this.config = config;
    this.state = 'configured';
    if (backend === 'software' && canSoftware(config)) { this._software(); return; }
    try {
      if (typeof AudioDecoder !== 'function') throw new DOMException('No native audio decoder', 'NotSupportedError');
      const gen = this.generation;
      this.native = new AudioDecoder({
        output: data => {
          if (gen !== this.generation || this.state !== 'configured') { data.close(); return; }
          this.pending.delete(data.timestamp);
          this.output(data);
        },
        error: err => {
          if (gen !== this.generation || this.state !== 'configured') return;
          if (unsupported(err) && canSoftware(this.config)) {
            const pending = [...this.pending.values()];
            this._software();
            for (const chunk of pending) {
              try { this.decode(chunk); } catch (failure) { this.error(failure); break; }
            }
          } else this.error(err);
        },
      });
      this.native.configure(nativeConfig(config));
      this.backend = 'webcodecs';
    } catch (err) {
      if (unsupported(err) && canSoftware(config)) this._software(); else throw err;
    }
  }
  _software() {
    this.generation++;
    try { this.native?.close(); } catch { /* already closed */ }
    this.native = null; this.pending.clear();
    this.software = new Mp2Decoder(); this.backend = 'software';
  }
  decode(chunk) {
    if (this.state !== 'configured') throw new Error('Audio decoder is not configured');
    if (this.software) {
      this.output(softwareFrame(this.software.decode(chunk.data, chunk.timestamp)));
    } else {
      // Retain only in-flight MP2 frames in case a nominally supported native
      // decoder asynchronously rejects the format before producing output.
      if (this.config.layer === 2) {
        this.pending.set(chunk.timestamp, { timestamp: chunk.timestamp, data: chunk.data.slice() });
        if (this.pending.size > 32) this.pending.delete(this.pending.keys().next().value);
      }
      this.native.decode(new EncodedAudioChunk({ type: 'key', timestamp: chunk.timestamp, data: chunk.data }));
    }
  }
  reset() {
    this.generation++;
    try { this.native?.close(); } catch { /* already closed */ }
    this.native = null; this.software = null; this.pending.clear();
    this.state = 'unconfigured'; this.backend = null;
  }
  close() { this.reset(); this.state = 'closed'; }
}
