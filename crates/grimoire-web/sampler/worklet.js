// One preloaded sound, key-mapped instrument or synth per node. Deliver absolute
// frame times, independent of the control thread's timer resolution.
function initSynth(api, preset) {
  const wave = ['sine', 'triangle', 'sawtooth', 'square'];
  const filter = ['lowpass', 'bandpass', 'highpass'];
  return api.synth_init(sampleRate, wave.indexOf(preset.osc1Type), wave.indexOf(preset.osc2Type),
    preset.osc2DetuneCents, preset.osc2OctaveOffset, preset.osc2Mix,
    filter.indexOf(preset.filterType), preset.filterFreqHz, preset.filterQ, preset.filterEnvAmountHz,
    preset.attack, preset.decay, preset.sustain, preset.release, preset.gain,
    preset.vibratoHz ?? 0, preset.vibratoDepthCents ?? 0);
}

class GrimoireSampler extends AudioWorkletProcessor {
  constructor({ processorOptions: { module, drums, zones = [], synth, notes = [] } }) {
    super();
    this.alive = true;
    this.renderedFrame = -1;
    this.pending = [];
    this.head = 0;
    const api = new WebAssembly.Instance(module).exports;
    this.api = api;
    this.synth = !!synth;
    this.running = false;
    // Already-open preview clients can still hold the previous WASM module.
    const transport = typeof api.transport_finalize === 'function';
    if (transport && !api.transport_init(sampleRate, this.synth, !!drums)) throw Error('Transport initialization failed');
    if (this.synth) {
      if (drums || zones.length) throw Error('Cannot mix samples and synth in one node');
      const ptr = initSynth(api, synth);
      if (!ptr) throw Error('Invalid synth preset');
      this.pcm = new Float32Array(api.memory.buffer, ptr, 128);
    } else {
      if (!api.init(sampleRate, drums ? 1 : 0)) throw Error('Unsupported sample rate');
      for (const { low, root, high, bytes } of zones) {
        const ptr = api.input(bytes.byteLength);
        if (!ptr) throw Error('Sample exceeds input limit');
        new Uint8Array(api.memory.buffer, ptr, bytes.byteLength).set(new Uint8Array(bytes));
        if (!api.add_zone(low, root, high)) throw Error('Invalid or overlapping sample zone');
      }
      const ptr = api.render();
      if (!ptr) throw Error('Sampler initialization failed');
      this.pcm = new Float32Array(api.memory.buffer, ptr, 256);
    }
    this.drums = drums;
    this.enqueue(notes);
    this.port.onmessage = ({ data }) => {
      if (data.type === 'notes') this.enqueue(data.notes);
      if (data.type === 'plan') {
        // Compile the complete clip outside process(). Once admitted, the
        // renderer can repeat it indefinitely without another host message.
        const { bpm, barBeats, loopBeats, notes, revision } = data;
        let ok = transport && api.transport_plan(bpm, barBeats, loopBeats);
        for (const n of notes) {
          if (!ok) break;
          ok = api.transport_note(n.pitch, n.velocity, n.startBeat, n.durationBeats);
        }
        if (ok) ok = api.transport_finalize();
        this.prepared = ok ? revision : null;
        this.port.postMessage({ type: 'prepared', revision, ok: !!ok });
      }
      if (data.type === 'launch' && this.prepared === data.revision) {
        this.prepared = null;
        const launch = data.tempoOnly ? api.transport_tempo : api.transport_start;
        if (!launch(data.frame, data.beat)) {
          this.port.postMessage({ type: 'transport-error', revision: data.revision });
          return;
        }
        this.running = true;
        if (currentFrame > data.frame) {
          this.port.postMessage({ type: 'late', frames: currentFrame - data.frame });
        }
      }
      if (data.type === 'reset' || data.type === 'dispose') {
        this.pending.length = this.head = 0;
        this.prepared = null;
        this.running = false;
        this.renderedFrame = -1;
        if (transport) api.transport_clear();
        else if (this.synth) api.synth_reset();
        else api.reset();
        if (data.type === 'dispose') this.alive = false;
      }
    };
    this.port.postMessage({ type: 'ready', transport: Number(transport) });
  }

  enqueue(notes) {
    if (this.synth) {
      for (const {id, key, velocity, frame, end} of notes) {
        if (Number.isInteger(id) && id >= 0 && id <= 0xffffffff &&
            Number.isInteger(key) && key >= 0 && key <= 127) {
          this.api.synth_schedule(id, key, velocity, frame, end);
        }
      }
      return;
    }
    const pending = this.pending.slice(this.head);
    for (const note of notes) {
      if (pending.length >= 4096) break;
      const { id, key, velocity, frame, end } = note;
      if (!Number.isInteger(id) || id < 0 || id > 0xffffffff ||
          !Number.isInteger(key) || key < 0 || key > 127 ||
          !(velocity > 0 && velocity <= 1) || !Number.isSafeInteger(frame) || frame < 0 ||
          (!this.drums && (!Number.isSafeInteger(end) || end <= frame))) continue;
      pending.push(note);
      if (!this.drums) pending.push({ id, frame: end, off: true });
    }
    this.pending = pending.sort((a, b) => a.frame - b.frame);
    this.head = 0;
  }

  process(_, outputs) {
    if (!this.alive) return false;
    const [left, right] = outputs[0];
    if (!right || left.length !== 128) return false;
    // Reconnecting a Web Audio graph can pull the same quantum twice.
    // The WASM output buffer is stable until the next render. Never advance
    // either the clip cursor or the voices twice for the same sample frame.
    if (this.renderedFrame !== currentFrame) {
      if (!this.renderBlock()) return false;
      this.renderedFrame = currentFrame;
    }
    if (this.synth) {
      left.set(this.pcm);
      right.set(this.pcm);
    } else {
      for (let i = 0; i < 128; i++) {
        left[i] = this.pcm[i];
        right[i] = this.pcm[i + 128];
      }
    }
    return true;
  }

  renderBlock() {
    if (this.running && !this.api.transport_process(currentFrame)) {
      this.running = false;
      this.api.transport_clear();
      this.port.postMessage({ type: 'transport-error' });
    }
    if (this.synth) return !!this.api.synth_render(currentFrame);
    while (this.head < this.pending.length) {
      const e = this.pending[this.head];
      if (e.frame >= currentFrame + 128) break;
      const offset = Math.max(0, e.frame - currentFrame);
      if (e.off) this.api.note_off(e.id, offset);
      else this.api.note_on(e.id, e.key, e.velocity, offset);
      this.head++;
    }
    return !!this.api.render();
  }
}
registerProcessor('grimoire-sampler', GrimoireSampler);
