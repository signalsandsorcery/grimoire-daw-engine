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

// Browsers refuse a page more than about 100 WebAssembly memories, so tracks share instances. Not all share one: a
// fault in a shared instance ends every track in it. A page uses one module per audio context: each node gets a copy
// of it, so two copies cannot be told apart, and the first one serves.
const TRACKS_PER_ROOM = 16;
const rooms = [];

// A place for one track: its instance (the room) and its number there. An older module has room for one track.
function enter(module) {
  let room = rooms.find((r) => r.api.track_add && !r.broken && r.tracks < TRACKS_PER_ROOM);
  if (!room) {
    room = { api: new WebAssembly.Instance(module).exports, tracks: 0, broken: false };
    rooms.push(room);
  }
  const track = room.api.track_add ? room.api.track_add() : 0;
  if (room.api.track_add && !track) throw Error('No room for another track');
  room.tracks++;
  return { room, track };
}

function leave(room, track) {
  room.tracks--;
  if (room.tracks === 0 || room.broken) {
    const at = rooms.indexOf(room);
    if (at >= 0) rooms.splice(at, 1);
  } else {
    room.api.track_remove(track);
  }
}

// When the page changes the audio graph just then, Chrome gives a new block the number of the block before it, sometimes
// two or three in a row, and the next number is right again. A voice that went by it played 128 frames twice and left out
// as many: a click. So a voice counts on by itself while the number lags behind. A number that is ahead is the context's
// own time: the voice goes on there. For one that stays behind it waits, as a clip cannot go back; so voices stay together.
const LAGS_AT_MOST = 8;
let newest = -1; // the last frame any voice here has rendered: a voice that starts meanwhile takes its first place from it

class GrimoireSampler extends AudioWorkletProcessor {
  constructor({ processorOptions }) {
    super();
    const { room, track } = enter(processorOptions.module);
    this.room = room;
    this.track = track;
    try {
      this.load(processorOptions);
    } catch (error) {
      this.close();
      throw error;
    }
  }

  // Calls into the instance act on this node's track. A fault closes the room to new tracks.
  with(act) {
    try {
      if (this.track) this.api.track_select(this.track);
      return act();
    } catch (error) {
      if (error instanceof WebAssembly.RuntimeError) this.room.broken = true;
      throw error;
    }
  }

  close() {
    if (!this.room) return;
    leave(this.room, this.track);
    this.room = null;
    this.alive = false;
  }

  // When any track of the room needs more memory, every view of it goes dead and forgets its place. The address holds.
  get pcm() {
    const { buffer } = this.api.memory;
    if (this.view?.buffer !== buffer) this.view = new Float32Array(buffer, this.address, this.synth ? 128 : 256);
    return this.view;
  }

  load(options) {
    this.api = this.room.api;
    this.with(() => this.prepare(options));
  }

  prepare({ drums, zones = [], synth, notes = [] }) {
    this.alive = true;
    this.next = -1;
    this.lagged = 0;
    this.pending = [];
    this.head = 0;
    const { api } = this;
    this.synth = !!synth;
    this.running = false;
    // Already-open preview clients can still hold the previous WASM module.
    const transport = typeof api.transport_finalize === 'function';
    if (transport && !api.transport_init(sampleRate, this.synth, !!drums)) throw Error('Transport initialization failed');
    if (this.synth) {
      if (drums || zones.length) throw Error('Cannot mix samples and synth in one node');
      const ptr = initSynth(api, synth);
      if (!ptr) throw Error('Invalid synth preset');
      this.address = ptr;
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
      this.address = ptr;
    }
    this.drums = drums;
    this.enqueue(notes);
    this.port.onmessage = ({ data }) => {
      if (this.room) this.with(() => this.receive(data));
    };
    this.port.postMessage({ type: 'ready', transport: Number(transport) });
    this.transport = transport;
  }

  receive(data) {
    const { api, transport } = this;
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
      if (transport) api.transport_clear();
      else if (this.synth) api.synth_reset();
      else api.reset();
      if (data.type === 'dispose') this.close();
    }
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
    const frame = this.place();
    if (frame < 0) return true;
    // No closure here: this runs for every block, and garbage would interrupt the audio.
    try {
      if (this.track) this.api.track_select(this.track);
      if (!this.renderBlock(frame)) return false;
    } catch (error) {
      this.room.broken = true;
      throw error;
    }
    const { pcm } = this;
    if (this.synth) {
      left.set(pcm);
      right.set(pcm);
    } else {
      for (let i = 0; i < 128; i++) {
        left[i] = pcm[i];
        right[i] = pcm[i + 128];
      }
    }
    return true;
  }

  // The frame this block begins on, or -1 while the voice waits for the context.
  place() {
    let frame = currentFrame;
    const expected = this.next < 0 && newest - frame <= LAGS_AT_MOST * 128 ? newest : this.next;
    if (expected > frame) {
      if (this.lagged === LAGS_AT_MOST) return -1;
      this.lagged++;
      frame = expected;
    } else this.lagged = 0;
    this.next = frame + 128;
    newest = frame;
    return frame;
  }

  renderBlock(frame) {
    if (this.running && !this.api.transport_process(frame)) {
      this.running = false;
      this.api.transport_clear();
      this.port.postMessage({ type: 'transport-error' });
    }
    if (this.synth) return !!this.api.synth_render(frame);
    while (this.head < this.pending.length) {
      const e = this.pending[this.head];
      if (e.frame >= frame + 128) break;
      const offset = Math.max(0, e.frame - frame);
      if (e.off) this.api.note_off(e.id, offset);
      else this.api.note_on(e.id, e.key, e.velocity, offset);
      this.head++;
    }
    return !!this.api.render();
  }
}
registerProcessor('grimoire-sampler', GrimoireSampler);
