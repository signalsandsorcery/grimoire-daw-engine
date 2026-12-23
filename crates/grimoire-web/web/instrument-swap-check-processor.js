// AudioWorklet processor for instrument-swap-check.html (MIT): plays Worker-rendered rings through an Aethergate
// RingCrossfader, as worklet.js does, and measures what was heard. Needs the ring module added to this scope.
class SwapCheck extends AudioWorkletProcessor {
  constructor() {
    super();
    const api = globalThis.aethergate.ring;
    this.api = api;
    this.xf = new api.RingCrossfader({ fadeFrames: 256, minStartFrames: 256 });
    this.rings = new Map();
    this.quantum = 0;
    this.rms = new Float32Array(48000 * 8 / 128); // 8 s of per-quantum RMS
    this.prev = 0;
    this.maxStep = 0;
    this.nonFinite = 0;
    this.port.onmessage = (ev) => {
      const m = ev.data;
      if (m.type === "instrumentRing") {
        const ring = new api.AudioRing(m.ring);
        this.rings.set(m.id, ring);
        this.xf.switchTo(ring, m.id);
      } else if (m.type === "report") {
        const underruns = {};
        for (const [id, ring] of this.rings) underruns[id] = ring.underruns();
        this.port.postMessage({
          type: "report",
          quanta: this.quantum,
          underruns,
          maxStep: this.maxStep,
          nonFinite: this.nonFinite,
          rms: this.rms.slice(0, Math.min(this.quantum, this.rms.length)),
        });
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    const l = out[0];
    const r = out[1] || out[0];
    this.xf.render(l, r);
    let s = 0;
    for (let i = 0; i < l.length; i++) {
      const v = l[i];
      if (!Number.isFinite(v)) this.nonFinite++;
      s += v * v;
      const step = Math.abs(v - this.prev);
      if (step > this.maxStep) this.maxStep = step;
      this.prev = v;
    }
    if (this.quantum < this.rms.length) this.rms[this.quantum] = Math.sqrt(s / l.length);
    this.quantum++;
    const retired = this.xf.takeRetired();
    if (retired.length) this.port.postMessage({ type: "instrumentRingRetired", ids: [...retired] });
    return true;
  }
}

registerProcessor("instrument-swap-check", SwapCheck);
