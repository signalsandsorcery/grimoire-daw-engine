import {
  InstrumentInstance,
  InstrumentSlot,
  findInstrument,
  instantiateEmscripten,
  utf8Decode,
  utf8Encode,
} from "./instrument-slot.js";

const RING_FADE_OUT = 256; // frames of fade when a Worker-rendered instrument stops

class GrimoireWorkletProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.exports = null;
    this.mem = null;
    this.pluginExports = null;
    this.pluginMem = null;
    this.counter = 0;
    this.pendingMessages = [];
    // A web instrument (WEB_INSTRUMENT_ABI_V1) in its own WebAssembly instance, mixed after the engine.
    this.instrument = new InstrumentSlot({
      onFault: (e) => this.port.postMessage({ type: "instrumentFault", message: String(e.message || e) }),
    });
    this.instrumentLoaded = false;
    // Worker-rendered instruments (instrument-host.js): rings played through an Aethergate RingCrossfader. Needs
    // the ring module added to this scope (audioWorklet.addModule) before the first "instrumentRing".
    this.ringFader = null;
    this.ringFadeOut = 0; // frames left of a fade-out started by "instrumentStop"
    this.ringStopRequested = false;
    this.ringL = new Float32Array(128);
    this.ringR = new Float32Array(128);
    this.instL = new Float32Array(128);
    this.instR = new Float32Array(128);

    const opts = (options && options.processorOptions) || {};
    const wasmBytes = opts.wasmBytes;
    const rate = opts.sampleRate || sampleRate || 48000;
    this.rate = rate;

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
        if (this.instrumentLoaded) this.instrument.queueMidi(0, 0x90, msg.key, msg.velocity);
      } else if (msg.type === "noteOff") {
        this.exports.grimoire_note_off(msg.key & 0x7f);
        if (this.instrumentLoaded) this.instrument.queueMidi(0, 0x80, msg.key, 0);
      } else if (msg.type === "instrumentMidi") {
        this.instrument.queueMidi(msg.frame | 0, msg.status, msg.data1, msg.data2);
      } else if (msg.type === "loadInstrument") {
        // { id, wasmModule: WebAssembly.Module, preset: ArrayBuffer, assets: [{ path, bytes }] }. The instrument's
        // registration module must have been added to this scope with audioWorklet.addModule first. Loading parses
        // the preset on this thread: do it before playback, or expect one late quantum.
        const t0 = currentTime;
        const started = Date.now();
        instantiateEmscripten(findInstrument(msg.id).create, msg.wasmModule)
          .then((mod) => {
            const inst = new InstrumentInstance(mod, this.rate, { polyphony: msg.polyphony || 16 });
            for (const a of msg.assets || []) inst.stageAsset(a.path, new Uint8Array(a.bytes));
            if ((msg.assets || []).length) inst.refreshAssets();
            if (msg.preset) inst.loadPreset(new Uint8Array(msg.preset));
            this.instrument.swapTo(inst);
            this.instrumentLoaded = true;
            this.port.postMessage({
              type: "instrumentLoaded",
              id: msg.id,
              requestId: msg.requestId,
              sourceInfo: inst.sourceInfo,
              loadMs: Date.now() - started,
              at: t0,
            });
          })
          .catch((err) => this.port.postMessage({ type: "error", message: String(err) }));
      } else if (msg.type === "instrumentRing") {
        // { ring: SharedArrayBuffer, id }: crossfade to this Worker-rendered ring once it is filled.
        const api = globalThis.aethergate && globalThis.aethergate.ring;
        if (!api) {
          this.port.postMessage({ type: "error", message: "instrumentRing: add the Aethergate ring module first" });
          return;
        }
        this.ringFader ??= new api.RingCrossfader({ fadeFrames: 256, minStartFrames: 256 });
        this.ringFadeOut = 0;
        this.ringStopRequested = false;
        this.ringFader.switchTo(new api.AudioRing(msg.ring), msg.id);
      } else if (msg.type === "recordArm") {
        this.exports.grimoire_record_arm(msg.armed ? 1 : 0);
      } else if (msg.type === "loadPluginWasm" && msg.wasmBytes) {
        WebAssembly.instantiate(msg.wasmBytes, {})
          .then((inst) => {
            const p = inst.instance.exports;
            const ver = p.familiar_abi_version();
            if (ver !== 0x46414d01) {
              throw new Error("Unsupported Familiar ABI version: 0x" + ver.toString(16));
            }
            p.familiar_prepare(this.rate, 128);
            p.familiar_set_param(0, Number(msg.gain ?? 0.5));
            this.pluginExports = p;
            this.pluginMem = p.memory;
            this.port.postMessage({ type: "pluginLoaded", id: msg.id, abi: "0x" + ver.toString(16) });
          })
          .catch((err) => {
            this.port.postMessage({ type: "error", message: String(err) });
          });
      } else if (msg.type === "rpc" && msg.json) {
        // AudioWorkletGlobalScope has no TextEncoder/TextDecoder.
        const enc = utf8Encode(msg.json);
        const ptr = this.exports.grimoire_alloc(enc.length);
        new Uint8Array(this.mem.buffer, ptr, enc.length).set(enc);
        const outPtr = this.exports.grimoire_rpc(ptr, enc.length);
        const outLen = this.exports.grimoire_rpc_out_len();
        const resp = outPtr ? utf8Decode(new Uint8Array(this.mem.buffer, outPtr, outLen)) : "";
        this.exports.grimoire_dealloc(ptr, enc.length);
        this.port.postMessage({ type: "rpc", response: resp });
      } else if (msg.type === "freezePcm") {
        // { trackId, left: Float32Array, right: Float32Array }: a web instrument's offline render becomes the
        // track's frozen audio.
        const n = Math.min(msg.left.length, msg.right.length);
        const bytes = n * 4;
        const lp = this.exports.grimoire_alloc(bytes);
        const rp = this.exports.grimoire_alloc(bytes);
        new Float32Array(this.mem.buffer, lp, n).set(msg.left.subarray(0, n));
        new Float32Array(this.mem.buffer, rp, n).set(msg.right.subarray(0, n));
        const kept = this.exports.grimoire_freeze_track_pcm(msg.trackId >>> 0, lp, rp, n);
        this.exports.grimoire_dealloc(lp, bytes);
        this.exports.grimoire_dealloc(rp, bytes);
        this.port.postMessage({ type: "frozenPcm", trackId: msg.trackId, frames: kept, requestId: msg.requestId });
      } else if (msg.type === "instrumentStop") {
        // The track was frozen or removed: fade the Worker-rendered instrument out.
        if (this.ringFader) {
          this.ringFadeOut = RING_FADE_OUT;
          this.ringStopRequested = true;
        }
      }
  }

  /** After a fade-out: retires every ring source and drops the fader (a later "instrumentRing" makes a new one). */
  stopRings() {
    this.ringStopRequested = false;
    const f = this.ringFader;
    const ids = [...f.takeRetired()];
    if (f.current) ids.push(f.current.id);
    if (f.next) ids.push(f.next.id);
    this.ringFader = null;
    if (ids.length) this.port.postMessage({ type: "instrumentRingRetired", ids });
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

    if (this.pluginExports && this.pluginMem && rendered > 0) {
      const p = this.pluginExports;
      const buf = this.pluginMem.buffer;
      new Float32Array(buf, p.familiar_in_ptr(0), rendered).set(out[0].subarray(0, rendered));
      if (out.length > 1) {
        new Float32Array(buf, p.familiar_in_ptr(1), rendered).set(out[1].subarray(0, rendered));
      }
      if (p.familiar_process(rendered) === 0) {
        out[0].set(new Float32Array(buf, p.familiar_out_ptr(0), rendered));
        if (out.length > 1) {
          out[1].set(new Float32Array(buf, p.familiar_out_ptr(1), rendered));
        }
      }
    }

    if (this.instrumentLoaded && rendered > 0) {
      const l = this.instL.subarray(0, rendered);
      const r = this.instR.subarray(0, rendered);
      this.instrument.render(l, r);
      for (let i = 0; i < rendered; i++) {
        out[0][i] += l[i];
        if (out.length > 1) out[1][i] += r[i];
      }
      for (const old of this.instrument.takeRetired()) old.destroy();
    }

    if (this.ringFader && rendered > 0) {
      const l = this.ringL.subarray(0, rendered);
      const r = this.ringR.subarray(0, rendered);
      this.ringFader.render(l, r);
      if (this.ringFadeOut > 0) {
        // Stopping: a linear fade to silence, then every source is retired.
        for (let i = 0; i < rendered; i++) {
          const g = Math.max(0, this.ringFadeOut - i) / RING_FADE_OUT;
          l[i] *= g;
          r[i] *= g;
        }
        this.ringFadeOut = Math.max(0, this.ringFadeOut - rendered);
      }
      for (let i = 0; i < rendered; i++) {
        out[0][i] += l[i];
        if (out.length > 1) out[1][i] += r[i];
      }
      if (this.ringStopRequested && this.ringFadeOut === 0) {
        this.stopRings();
      } else {
        const retired = this.ringFader.takeRetired();
        if (retired.length) this.port.postMessage({ type: "instrumentRingRetired", ids: retired });
      }
    }

    // Meter what is heard: the engine plus any instrument and ring sources, the loudest block since the last post.
    let peak = this.meterPeak || 0;
    for (let c = 0; c < out.length; c++) {
      const ch = out[c];
      for (let i = 0; i < frames; i++) {
        const a = Math.abs(ch[i]);
        if (a > peak) peak = a;
      }
    }
    if ((++this.counter & 7) === 0) {
      this.port.postMessage({ type: "meter", peak: Math.max(peak, this.exports.grimoire_peak()) });
      peak = 0;
    }
    this.meterPeak = peak;
    return true;
  }
}

registerProcessor("grimoire-worklet", GrimoireWorkletProcessor);
