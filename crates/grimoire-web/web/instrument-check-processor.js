// AudioWorklet processor for instrument-check.html (MIT): plays one note on a registered web instrument.
import { InstrumentInstance, InstrumentSlot, findInstrument, instantiateEmscripten } from "./instrument-slot.js";

class InstrumentCheck extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const { id, wasmModule, preset, noteSeconds = 1.5 } = options.processorOptions;
    this.slot = new InstrumentSlot({ onFault: (e) => this.port.postMessage({ type: "fault", message: String(e) }) });
    this.quantum = 0;
    this.offAt = Math.floor((noteSeconds * sampleRate) / 128);
    const started = Date.now();
    instantiateEmscripten(findInstrument(id).create, wasmModule)
      .then((mod) => {
        const inst = new InstrumentInstance(mod, sampleRate);
        const t = Date.now();
        if (preset) inst.loadPreset(new Uint8Array(preset));
        this.slot.swapTo(inst);
        this.port.postMessage({
          type: "ready",
          sourceInfo: inst.sourceInfo,
          blockSize: inst.block,
          instantiateMs: t - started,
          presetLoadMs: Date.now() - t,
          scope: typeof AudioWorkletGlobalScope !== "undefined" ? "AudioWorkletGlobalScope" : "other",
        });
      })
      .catch((e) => this.port.postMessage({ type: "error", message: String(e && e.stack ? e.stack : e) }));
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    if (this.quantum === 0) this.slot.queueMidi(0, 0x90, 60, 110);
    if (this.quantum === this.offAt) this.slot.queueMidi(0, 0x80, 60, 0);
    this.slot.render(out[0], out[1] || out[0]);
    this.quantum++;
    return true;
  }
}

registerProcessor("instrument-check", InstrumentCheck);
