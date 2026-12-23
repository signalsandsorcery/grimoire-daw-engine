// Web instrument host for AudioWorklet and Worker scopes (MIT).
//
// Hosts any module that exports the WEB_INSTRUMENT_ABI_V1 table described in familiar-plugin-sdk's
// docs/web-instrument-abi.md, in its own WebAssembly instance and memory. Nothing here names or bundles a
// particular synth: instruments are found at runtime in `globalThis.webInstruments`, where an instrument's own
// registration module (loaded with audioWorklet.addModule or importScripts) puts its factory.
//
// - InstrumentInstance: one instance; blocks of the instrument's size; traps become InstrumentTrap.
// - InstrumentSlot: what a track plays. Renders 128-frame quanta from instrument blocks, delivers timed MIDI
//   from a preallocated queue, silences a trapped instance, and crossfades to a standby instance on a quantum
//   boundary when the preset changes.
//
// The audio-thread paths (queueMidi, render) allocate nothing.

export const WEB_INSTRUMENT_ABI_V1 = 0x46574901;
export const DEFAULT_POLYPHONY = 16;
export const QUANTUM = 128;
export const MAX_BLOCK = 128;
export const MIDI_QUEUE = 1024;
const NONE = Object.freeze([]);

/** An instrument trapped (a WebAssembly.RuntimeError inside its memory). Only its slot is affected. */
// AudioWorkletGlobalScope has no TextEncoder/TextDecoder, so strings crossing the ABI use these.
export function utf8Encode(text) {
  const out = [];
  for (const ch of text) {
    const c = ch.codePointAt(0);
    if (c < 0x80) out.push(c);
    else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
    else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
  }
  return Uint8Array.from(out);
}

export function utf8Decode(bytes) {
  let s = "";
  for (let i = 0; i < bytes.length; ) {
    const b = bytes[i];
    const n = b < 0x80 ? 1 : b >= 0xf0 ? 4 : b >= 0xe0 ? 3 : b >= 0xc0 ? 2 : 1;
    let c = n === 1 ? (b < 0x80 ? b : 0xfffd) : b & (0xff >> (n + 1));
    for (let k = 1; k < n; k++) c = (c << 6) | ((bytes[i + k] ?? 0x80) & 63);
    s += String.fromCodePoint(c > 0x10ffff ? 0xfffd : c);
    i += n;
  }
  return s;
}

export class InstrumentTrap extends Error {
  constructor(cause) {
    super("the instrument trapped and is silenced: " + String(cause && cause.message ? cause.message : cause));
    this.name = "InstrumentTrap";
    this.cause = cause;
  }
}

/** The registered instrument `id`, or an error naming what to load. */
export function findInstrument(id, scope = globalThis) {
  const entry = scope.webInstruments && scope.webInstruments[id];
  if (!entry) {
    throw new Error(`no instrument "${id}" is registered: load its registration module into this scope first`);
  }
  if (entry.abi !== WEB_INSTRUMENT_ABI_V1) {
    throw new Error(
      `instrument "${id}" reports ABI 0x${(entry.abi >>> 0).toString(16)} and this host needs 0x${WEB_INSTRUMENT_ABI_V1.toString(16)}`,
    );
  }
  return entry;
}

/**
 * Instantiates an Emscripten-built instrument from an already compiled WebAssembly.Module, synchronously
 * inside the factory's instantiateWasm hook (no fetch, which worklet scopes do not have).
 */
export async function instantiateEmscripten(create, wasmModule) {
  return create({
    instantiateWasm(imports, done) {
      const instance = new WebAssembly.Instance(wasmModule, imports);
      done(instance, wasmModule);
      return instance.exports;
    },
  });
}

/** Is `rel` a path an instrument may stage an asset at (relative, no "..", no backslash, no NUL)? */
export function isSafeAssetPath(rel) {
  return (
    typeof rel === "string" &&
    rel.length > 0 &&
    !rel.startsWith("/") &&
    !rel.includes("\\") &&
    !rel.includes("\0") &&
    rel.split("/").every((seg) => seg.length > 0 && seg !== "..")
  );
}

/** One instrument instance behind the export table. */
export class InstrumentInstance {
  /**
   * @param mod Emscripten module object (`_wasm_synth_*`, `_malloc`, `HEAPU8`) or raw instance exports
   *   (`wasm_synth_*`, `malloc`, `memory`).
   */
  constructor(mod, sampleRate, { polyphony = DEFAULT_POLYPHONY } = {}) {
    const fn = (name) => {
      const f = mod["_" + name] || mod[name];
      if (typeof f !== "function") throw new Error(`the instrument does not export ${name}`);
      return f;
    };
    this.mod = mod;
    this.create = fn("wasm_synth_create");
    this.destroyFn = fn("wasm_synth_destroy");
    this.stageFn = fn("wasm_synth_stage_asset");
    this.refreshFn = fn("wasm_synth_refresh_assets");
    this.polyFn = fn("wasm_synth_set_polyphony");
    this.loadFn = fn("wasm_synth_load_preset");
    this.midiFn = fn("wasm_synth_midi_event");
    this.processFn = fn("wasm_synth_process_32");
    this.malloc = fn("malloc");
    this.free = fn("free");
    const info = mod._wasm_synth_source_info || mod.wasm_synth_source_info;
    this.lastErrorFn = mod._wasm_synth_last_error || mod.wasm_synth_last_error || null;
    this.block = fn("wasm_synth_get_block_size")();
    if (!(this.block >= 1 && this.block <= MAX_BLOCK)) {
      throw new Error(`the instrument renders blocks of ${this.block} frames; this host serves 1 to ${MAX_BLOCK}`);
    }
    this.handle = this.create(sampleRate);
    if (!this.handle) throw new Error(`the instrument could not create an instance${this.lastError()}`);
    this.bufL = this.malloc(this.block * 4);
    this.bufR = this.malloc(this.block * 4);
    this.trapped = false;
    this.sourceInfo = info ? this.readCString(info()) : null;
    this.polyFn(this.handle, polyphony);
  }

  /** ": <message>" for the last C++ exception the instrument caught at its ABI, or "" (optional export). */
  lastError() {
    const msg = this.lastErrorFn ? this.readCString(this.lastErrorFn()) : "";
    return msg ? `: ${msg}` : "";
  }

  heapU8() {
    return this.mod.HEAPU8 || new Uint8Array(this.mod.memory.buffer);
  }

  heapF32() {
    return this.mod.HEAPF32 || new Float32Array(this.mod.memory.buffer);
  }

  readCString(ptr) {
    const heap = this.heapU8();
    let end = ptr;
    while (heap[end] !== 0) end++;
    return utf8Decode(heap.subarray(ptr, end));
  }

  /** Copies `bytes` into the instrument's memory for one call; frees afterwards. Control thread only. */
  withBytes(bytes, f) {
    const ptr = this.malloc(Math.max(1, bytes.length));
    try {
      this.heapU8().set(bytes, ptr);
      return f(ptr, bytes.length);
    } finally {
      this.free(ptr);
    }
  }

  stageAsset(relPath, bytes) {
    if (!isSafeAssetPath(relPath)) throw new Error(`unsafe asset path "${relPath}"`);
    const path = utf8Encode(relPath + "\0");
    const ok = this.withBytes(path, (p) => this.withBytes(bytes, (b, n) => this.stageFn(p, b, n)));
    if (!ok) throw new Error(`the instrument refused the asset "${relPath}"`);
  }

  refreshAssets() {
    this.refreshFn(this.handle);
  }

  setPolyphony(voices) {
    this.polyFn(this.handle, voices | 0);
  }

  /** Loads a preset file (a VST2 .fxp chunk header may be present). Parses and allocates: not on a heard instance. */
  loadPreset(bytes) {
    const ok = this.withBytes(bytes, (b, n) => this.loadFn(this.handle, b, n));
    if (!ok) throw new Error(`the instrument could not read the preset${this.lastError()}`);
  }

  midi(status, data1, data2) {
    if (!this.trapped) this.midiFn(this.handle, status, data1, data2);
  }

  /** Renders one block into `left`/`right` at `offset`. Throws InstrumentTrap once; silent after. */
  renderBlock(left, right, offset) {
    if (this.trapped) {
      left.fill(0, offset, offset + this.block);
      right.fill(0, offset, offset + this.block);
      return;
    }
    try {
      this.processFn(this.handle, this.bufL, this.bufR);
    } catch (e) {
      this.trapped = true;
      left.fill(0, offset, offset + this.block);
      right.fill(0, offset, offset + this.block);
      throw new InstrumentTrap(e);
    }
    const heap = this.heapF32();
    const l = this.bufL >> 2;
    const r = this.bufR >> 2;
    for (let i = 0; i < this.block; i++) {
      const a = heap[l + i];
      const b = heap[r + i];
      left[offset + i] = Number.isFinite(a) ? a : 0;
      right[offset + i] = Number.isFinite(b) ? b : 0;
    }
  }

  destroy() {
    if (!this.handle) return;
    if (!this.trapped) {
      this.free(this.bufL);
      this.free(this.bufR);
      this.destroyFn(this.handle);
    }
    this.handle = 0;
  }
}

/** Renders one instance a quantum at a time, keeping the rest of a block for the next call. */
class BlockCursor {
  constructor(instance) {
    this.instance = instance;
    this.len = instance.block;
    this.left = new Float32Array(this.len);
    this.right = new Float32Array(this.len);
    this.pos = this.len;
  }
}

/**
 * What one track plays: an active instance, an optional outgoing one fading out, timed MIDI.
 *
 * Preset changes: build and load a standby InstrumentInstance (`prepare`), then `swapTo` it. The swap
 * happens at the start of the next quantum with an equal-power crossfade of `fadeFrames`. Held notes are
 * released on the outgoing instance after it has faded.
 */
export class InstrumentSlot {
  constructor({ fadeFrames = QUANTUM, onFault = null } = {}) {
    this.active = null;
    this.outgoing = null;
    this.next = null;
    this.fadeFrames = fadeFrames;
    this.fadePos = 0;
    this.onFault = onFault;
    this.queue = new Int32Array(MIDI_QUEUE * 2); // [frame, status | d1 << 8 | d2 << 16]
    this.queued = 0;
    this.dropped = 0;
    this.scratchL = new Float32Array(QUANTUM);
    this.scratchR = new Float32Array(QUANTUM);
    this.retired = [];
  }

  /** Plays `instance` from the next quantum, crossfading from what plays now. */
  swapTo(instance) {
    this.next = new BlockCursor(instance);
  }

  /** Queues a MIDI message at `frame` of the next quantum (0 to 127; later frames are clamped). */
  queueMidi(frame, status, data1, data2) {
    if (this.queued >= MIDI_QUEUE) {
      this.dropped++;
      return false;
    }
    const i = this.queued * 2;
    this.queue[i] = Math.max(0, Math.min(QUANTUM - 1, frame | 0));
    this.queue[i + 1] = (status & 0xff) | ((data1 & 0x7f) << 8) | ((data2 & 0x7f) << 16);
    this.queued++;
    return true;
  }

  /** Instances the slot no longer plays, for the host to destroy off the audio path. */
  takeRetired() {
    if (this.retired.length === 0) return NONE;
    const r = this.retired;
    this.retired = [];
    return r;
  }

  /** Renders `left.length` (at most 128) frames. */
  render(left, right) {
    const frames = Math.min(left.length, right.length, QUANTUM);
    if (this.next) {
      if (this.outgoing) this.retire(this.outgoing);
      this.outgoing = this.active;
      this.active = this.next;
      this.next = null;
      this.fadePos = 0;
    }
    if (!this.active) {
      left.fill(0);
      right.fill(0);
      this.queued = 0;
      return;
    }
    this.renderCursor(this.active, left, right, frames, true);
    if (this.outgoing) {
      const ol = this.scratchL;
      const or = this.scratchR;
      this.renderCursor(this.outgoing, ol, or, frames, false);
      const n = this.fadeFrames;
      for (let i = 0; i < frames; i++) {
        const t = Math.min(1, (this.fadePos + i) / n);
        const gin = Math.sin(t * Math.PI * 0.5);
        const gout = Math.cos(t * Math.PI * 0.5);
        left[i] = left[i] * gin + ol[i] * gout;
        right[i] = right[i] * gin + or[i] * gout;
      }
      this.fadePos += frames;
      if (this.fadePos >= n) {
        this.outgoing.instance.midi(0xb0, 123, 0);
        this.retire(this.outgoing);
        this.outgoing = null;
      }
    }
    this.queued = 0;
  }

  retire(cursor) {
    this.retired.push(cursor.instance);
  }

  /** Block loop for one cursor; MIDI goes only to the active one. */
  renderCursor(c, left, right, frames, deliver) {
    const len = c.len;
    let next = 0;
    let i = 0;
    while (i < frames) {
      if (c.pos === len) {
        const horizon = i + len;
        while (deliver && next < this.queued && this.queue[next * 2] < horizon) {
          const m = this.queue[next * 2 + 1];
          c.instance.midi(m & 0xff, (m >> 8) & 0x7f, (m >> 16) & 0x7f);
          next++;
        }
        try {
          c.instance.renderBlock(c.left, c.right, 0);
        } catch (e) {
          if (this.onFault) this.onFault(e);
        }
        c.pos = 0;
      }
      const take = Math.min(len - c.pos, frames - i);
      for (let k = 0; k < take; k++) {
        left[i + k] = c.left[c.pos + k];
        right[i + k] = c.right[c.pos + k];
      }
      c.pos += take;
      i += take;
    }
    while (deliver && next < this.queued) {
      const m = this.queue[next * 2 + 1];
      c.instance.midi(m & 0xff, (m >> 8) & 0x7f, (m >> 16) & 0x7f);
      next++;
    }
  }
}

/**
 * Renders `seconds` of `slot` faster than realtime (offline freeze in a Worker), calling `events(quantumIndex,
 * slot)` before each quantum to queue that quantum's MIDI. Returns [left, right] Float32Arrays.
 */
export function renderOffline(slot, sampleRate, seconds, events = null) {
  const quanta = Math.ceil((seconds * sampleRate) / QUANTUM);
  const left = new Float32Array(quanta * QUANTUM);
  const right = new Float32Array(quanta * QUANTUM);
  for (let q = 0; q < quanta; q++) {
    if (events) events(q, slot);
    slot.render(left.subarray(q * QUANTUM, (q + 1) * QUANTUM), right.subarray(q * QUANTUM, (q + 1) * QUANTUM));
  }
  return [left, right];
}
