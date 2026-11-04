// AudioWorklet processor. Not imported directly: player.js concatenates
// audio-core.js and this file into one module (AudioRing comes from there)
// and loads it with audioWorklet.addModule(blob URL), so the worklet needs no
// separate build step.
//
// Messages in:  {type:'pcm', planes: Float32Array[], ticks, rate, gen}
//               {type:'flush', gen}   {type:'target', value}
// Messages out: the ring report plus ctxTime (the AudioContext time the
//               reported position refers to: the end of the rendered quantum)
//               and gen, every 8 render quanta (~21 ms at 48 kHz).
/* global AudioWorkletProcessor, registerProcessor, sampleRate, currentTime, AudioRing */

class PlutoSatAudioProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const o = options.processorOptions || {};
    this.ring = new AudioRing({ inRate: o.inRate || sampleRate, outRate: sampleRate, target: o.target || 0.12 });
    this.gen = o.gen || 0;          // the main thread's flush generation when the node was made
    this.n = 0;
    this.port.onmessage = (e) => {
      const m = e.data;
      if (m.type === 'pcm') {
        if (m.gen !== this.gen) return;          // decoded before a flush: old timeline
        if (m.rate && m.rate !== this.ring.inRate) this.ring.setRates(m.rate, sampleRate);
        this.ring.push(m.planes, m.ticks);
      } else if (m.type === 'flush') {
        this.gen = m.gen;
        this.ring.flush();
      } else if (m.type === 'target') {
        this.ring.setTarget(m.value);
      }
    };
  }

  process(inputs, outputs) {
    const out = outputs[0];
    const n = out[0].length;
    this.ring.read(out, n);
    if ((++this.n & 7) === 0) {
      const r = this.ring.report();
      r.ctxTime = currentTime + n / sampleRate;
      r.gen = this.gen;
      this.port.postMessage(r);
    }
    return true;
  }
}

registerProcessor('plutosat-audio', PlutoSatAudioProcessor);
