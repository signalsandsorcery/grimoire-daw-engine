// One preloaded sound or key-mapped instrument per node. Deliver absolute
// frame times, independent of the control thread's timer resolution.
class GrimoireSampler extends AudioWorkletProcessor {
  constructor({ processorOptions: { module, drums, zones, notes = [] } }) {
    super();
    this.alive = true;
    this.pending = [];
    this.head = 0;
    const api = new WebAssembly.Instance(module).exports;
    if (!api.init(sampleRate, drums ? 1 : 0)) throw Error('Unsupported sample rate');
    for (const { low, root, high, bytes } of zones) {
      const ptr = api.input(bytes.byteLength);
      if (!ptr) throw Error('Sample exceeds input limit');
      new Uint8Array(api.memory.buffer, ptr, bytes.byteLength).set(new Uint8Array(bytes));
      if (!api.add_zone(low, root, high)) throw Error('Invalid or overlapping sample zone');
    }
    this.api = api;
    const ptr = api.render();
    if (!ptr) throw Error('Sampler initialization failed');
    this.pcm = new Float32Array(api.memory.buffer, ptr, 256);
    this.drums = drums;
    this.enqueue(notes);
    this.port.onmessage = ({ data }) => {
      if (data.type === 'notes') this.enqueue(data.notes);
      if (data.type === 'reset' || data.type === 'dispose') {
        this.pending.length = this.head = 0;
        api.reset();
        if (data.type === 'dispose') this.alive = false;
      }
    };
    this.port.postMessage({ type: 'ready' });
  }

  enqueue(notes) {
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
    while (this.head < this.pending.length) {
      const e = this.pending[this.head];
      if (e.frame >= currentFrame + 128) break;
      const offset = Math.max(0, e.frame - currentFrame);
      if (e.off) this.api.note_off(e.id, offset);
      else this.api.note_on(e.id, e.key, e.velocity, offset);
      this.head++;
    }
    if (!this.api.render()) return false;
    for (let i = 0; i < 128; i++) {
      left[i] = this.pcm[i];
      right[i] = this.pcm[i + 128];
    }
    return true;
  }
}
registerProcessor('grimoire-sampler', GrimoireSampler);
