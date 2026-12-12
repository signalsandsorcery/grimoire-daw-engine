class GrimoireWorkletProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.exports = null;
    this.mem = null;
    this.counter = 0;
    this.pendingMessages = [];

    const opts = (options && options.processorOptions) || {};
    const wasmBytes = opts.wasmBytes;
    const rate = opts.sampleRate || sampleRate || 48000;

    if (wasmBytes) {
      WebAssembly.instantiate(wasmBytes, {})
        .then((inst) => {
          this.exports = inst.instance.exports;
          this.mem = this.exports.memory;
          this.exports.grimoire_init(rate);
          for (const queued of this.pendingMessages) {
            this.handleMessage(queued);
          }
          this.pendingMessages = [];
          this.port.postMessage({ type: "ready" });
        })
        .catch((err) => {
          this.port.postMessage({ type: "error", message: String(err) });
        });
    }

    this.port.onmessage = (ev) => {
      const msg = ev.data || {};
      if (!this.exports) {
        this.pendingMessages.push(msg);
        return;
      }
      this.handleMessage(msg);
    };
  }

  handleMessage(msg) {
      if (msg.type === "play") {
        this.exports.grimoire_play(Number(msg.toneHz) || 220);
      } else if (msg.type === "stop") {
        this.exports.grimoire_stop();
      } else if (msg.type === "gain") {
        this.exports.grimoire_set_track_gain(Number(msg.value));
      } else if (msg.type === "mute") {
        this.exports.grimoire_set_track_mute(msg.value ? 1 : 0);
      } else if (msg.type === "eq") {
        this.exports.grimoire_set_eq_freq(Number(msg.value));
      } else if (msg.type === "delayMix") {
        this.exports.grimoire_set_delay_mix(Number(msg.value));
      } else if (msg.type === "testPlugin") {
        const res = this.exports.grimoire_test_plugin(Number(msg.kind) || 0);
        this.port.postMessage({ type: "plugin", id: msg.id, result: res });
      } else if (msg.type === "saveSnapshot") {
        const rev = this.exports.grimoire_save_snapshot();
        this.port.postMessage({ type: "snapshot", revision: String(rev) });
      } else if (msg.type === "noteOn") {
        this.exports.grimoire_note_on(msg.key & 0x7f, msg.velocity & 0x7f);
      } else if (msg.type === "noteOff") {
        this.exports.grimoire_note_off(msg.key & 0x7f);
      } else if (msg.type === "recordArm") {
        this.exports.grimoire_record_arm(msg.armed ? 1 : 0);
      } else if (msg.type === "rpc" && msg.json) {
        const enc = new TextEncoder().encode(msg.json);
        const ptr = this.exports.grimoire_alloc(enc.length);
        new Uint8Array(this.mem.buffer, ptr, enc.length).set(enc);
        const outPtr = this.exports.grimoire_rpc(ptr, enc.length);
        const outLen = this.exports.grimoire_rpc_out_len();
        const resp = new TextDecoder().decode(new Uint8Array(this.mem.buffer, outPtr, outLen));
        this.exports.grimoire_dealloc(ptr, enc.length);
        this.port.postMessage({ type: "rpc", response: resp });
      }
  }

  process(inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const frames = out[0].length;
    if (!this.exports || !this.mem) {
      for (let c = 0; c < out.length; c++) out[c].fill(0);
      return true;
    }

    const inp = inputs[0] && inputs[0][0];
    if (inp && inp.length === frames && this.exports.grimoire_record_input) {
      const inPtr = this.exports.grimoire_alloc(frames * 4);
      new Float32Array(this.mem.buffer, inPtr, frames).set(inp);
      this.exports.grimoire_record_input(inPtr, frames);
      this.exports.grimoire_dealloc(inPtr, frames * 4);
    }

    const rendered = this.exports.grimoire_render(frames);
    const ptr = this.exports.grimoire_out_ptr();
    const view = new Float32Array(this.mem.buffer, ptr, rendered * 2);
    for (let i = 0; i < rendered; i++) {
      out[0][i] = view[i * 2];
      if (out.length > 1) out[1][i] = view[i * 2 + 1];
    }

    if ((++this.counter & 7) === 0) {
      this.port.postMessage({ type: "meter", peak: this.exports.grimoire_peak() });
    }
    return true;
  }
}

registerProcessor("grimoire-worklet", GrimoireWorkletProcessor);
