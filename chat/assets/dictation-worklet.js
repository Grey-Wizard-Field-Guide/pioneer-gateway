// Same-origin AudioWorkletProcessor for 16 kHz mono dictation capture.
// Emits 1024-sample (64 ms @ 16 kHz) mono Float32Array chunks off the main thread
// and never copies input samples into outputs (zero speaker loopback).
const CHUNK_SAMPLES = 1024;

class PioneerDictationProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._buf = new Float32Array(CHUNK_SAMPLES);
    this._pos = 0;
    this._stopped = false;
    this.port.onmessage = (ev) => {
      if (ev.data === 'flush') {
        if (this._pos > 0) {
          const out = this._buf.slice(0, this._pos);
          this._pos = 0;
          this.port.postMessage(out, [out.buffer]);
        }
        this._stopped = true;
      }
    };
  }

  process(inputs) {
    if (this._stopped) return false;
    const ch = inputs[0] && inputs[0][0];
    if (ch) {
      let i = 0;
      while (i < ch.length) {
        const take = Math.min(ch.length - i, CHUNK_SAMPLES - this._pos);
        this._buf.set(ch.subarray(i, i + take), this._pos);
        this._pos += take;
        i += take;
        if (this._pos === CHUNK_SAMPLES) {
          const out = this._buf;
          this._buf = new Float32Array(CHUNK_SAMPLES);
          this._pos = 0;
          this.port.postMessage(out, [out.buffer]);
        }
      }
    }
    return true;
  }
}

registerProcessor('pioneer-dictation-processor', PioneerDictationProcessor);
