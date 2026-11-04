// AudioWorklet processor that forwards input channel 0 to the main thread
// in blocks of ~85 ms, with the AudioContext time of the first sample.
class Ft8Capture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.buf = new Float32Array(4096);
    this.n = 0;
    this.t0 = 0;
  }
  process(inputs) {
    const ch = inputs[0] && inputs[0][0];
    if (!ch) return true;
    if (this.n === 0) this.t0 = currentTime;
    this.buf.set(ch, this.n);
    this.n += ch.length;
    if (this.n + 128 > this.buf.length) {
      this.port.postMessage({ samples: this.buf.slice(0, this.n), contextTime: this.t0, sampleRate });
      this.n = 0;
    }
    return true;
  }
}
registerProcessor('ft8-capture', Ft8Capture);
