// Tests for instrument-slot.js. Run: node --test crates/grimoire-web/web/instrument-slot.test.mjs
//
// The fake instrument tests always run. Set SURGE_HEADLESS_DIR to a surge-wasm-headless build directory
// (holding surge_headless.worklet.mjs, .mjs and .wasm) and SURGE_PATCHES to its factory patches to also run a
// real instrument through the same paths. That module is GPL and is only loaded at runtime, never bundled.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { performance } from "node:perf_hooks";

import {
  InstrumentInstance,
  InstrumentSlot,
  InstrumentTrap,
  QUANTUM,
  WEB_INSTRUMENT_ABI_V1,
  findInstrument,
  instantiateEmscripten,
  utf8Decode,
  utf8Encode,
  isSafeAssetPath,
  renderOffline,
} from "./instrument-slot.js";

/**
 * A raw-exports instrument in plain JS: 32-frame blocks of a constant level while a note is held. Its
 * "memory" is a real ArrayBuffer so the host's copies are exercised. `trapAt` throws a RuntimeError.
 */
function fakeExports({ level = 0.5, trapAt = -1 } = {}) {
  const memory = { buffer: new ArrayBuffer(1 << 16) };
  let top = 1024;
  const st = { held: 0, blocks: 0, midi: [], preset: null, assets: {}, poly: 0, destroyed: false };
  const ex = {
    memory,
    malloc: (n) => {
      const p = top;
      top += (n + 7) & ~7;
      return p;
    },
    free: () => {},
    wasm_synth_get_block_size: () => 32,
    wasm_synth_create: () => 8,
    wasm_synth_destroy: () => {
      st.destroyed = true;
    },
    wasm_synth_stage_asset: (p, b, n) => {
      const u8 = new Uint8Array(memory.buffer);
      let e = p;
      while (u8[e]) e++;
      st.assets[new TextDecoder().decode(u8.subarray(p, e))] = n;
      return 1;
    },
    wasm_synth_refresh_assets: () => {},
    wasm_synth_set_polyphony: (_, v) => {
      st.poly = v;
    },
    wasm_synth_load_preset: (_, b, n) => {
      st.preset = new Uint8Array(memory.buffer, b, n)[0];
      return n > 0 ? 1 : 0;
    },
    wasm_synth_midi_event: (_, s, d1, d2) => {
      st.midi.push([st.blocks, s, d1, d2]);
      if ((s & 0xf0) === 0x90 && d2 > 0) st.held++;
      else if ((s & 0xf0) === 0x80 || (s & 0xf0) === 0x90) st.held = Math.max(0, st.held - 1);
      else if ((s & 0xf0) === 0xb0 && d1 === 123) st.held = 0;
    },
    wasm_synth_process_32: (_, l, r) => {
      if (st.blocks === trapAt) throw new WebAssembly.RuntimeError("unreachable");
      const f = new Float32Array(memory.buffer);
      const v = st.held ? level : 0;
      f.fill(v, l >> 2, (l >> 2) + 32);
      f.fill(v, r >> 2, (r >> 2) + 32);
      st.blocks++;
    },
  };
  return { ex, st };
}

test("a quantum is four blocks and a note is heard from the block it falls in", () => {
  const { ex, st } = fakeExports();
  const inst = new InstrumentInstance(ex, 48000);
  assert.equal(st.poly, 16, "default polyphony");
  const slot = new InstrumentSlot();
  slot.swapTo(inst);
  slot.queueMidi(40, 0x90, 60, 100);
  const l = new Float32Array(QUANTUM);
  const r = new Float32Array(QUANTUM);
  slot.render(l, r);
  assert.equal(st.blocks, 4);
  assert.deepEqual(st.midi[0], [1, 0x90, 60, 100], "delivered before block 1 (frames 32 to 63)");
  // The first quantum after a swap fades in from silence; the next is the plain level.
  slot.render(l, r);
  assert.ok(l.every((s) => s === 0.5) && r.every((s) => s === 0.5));
});

test("a trap silences only that slot, once reported", () => {
  const faults = [];
  const { ex, st } = fakeExports({ trapAt: 5 });
  const slot = new InstrumentSlot({ onFault: (e) => faults.push(e) });
  slot.swapTo(new InstrumentInstance(ex, 48000));
  slot.queueMidi(0, 0x90, 60, 100);
  const l = new Float32Array(QUANTUM);
  const r = new Float32Array(QUANTUM);
  slot.render(l, r);
  slot.render(l, r);
  assert.equal(faults.length, 1);
  assert.ok(faults[0] instanceof InstrumentTrap);
  assert.ok(l.subarray(32).every((s) => s === 0), "silent from the trapped block on");
  slot.render(l, r);
  assert.ok(l.every((s) => s === 0) && faults.length === 1 && st.blocks === 5);
});

test("a preset swap crossfades with equal power and retires the old instance", () => {
  const a = fakeExports({ level: 1 });
  const b = fakeExports({ level: 1 });
  const slot = new InstrumentSlot();
  slot.swapTo(new InstrumentInstance(a.ex, 48000));
  slot.queueMidi(0, 0x90, 60, 100);
  const l = new Float32Array(QUANTUM);
  const r = new Float32Array(QUANTUM);
  slot.render(l, r);
  slot.render(l, r);
  const next = new InstrumentInstance(b.ex, 48000);
  next.loadPreset(new Uint8Array([7]));
  assert.equal(b.st.preset, 7);
  next.midi(0x90, 60, 100); // the host re-voices held notes on the standby before the swap
  slot.swapTo(next);
  slot.render(l, r);
  for (let i = 0; i < QUANTUM; i++) {
    const t = i / QUANTUM;
    const expect = Math.sin(t * Math.PI * 0.5) + Math.cos(t * Math.PI * 0.5);
    assert.ok(Math.abs(l[i] - expect) < 1e-6, `frame ${i}`);
  }
  assert.deepEqual(a.st.midi.at(-1).slice(1), [0xb0, 123, 0], "the old instance's notes are released");
  const retired = slot.takeRetired();
  assert.equal(retired.length, 1);
  retired[0].destroy();
  assert.ok(a.st.destroyed);
});

test("the midi queue is fixed and counts what it drops", () => {
  const slot = new InstrumentSlot();
  for (let i = 0; i < 1024; i++) assert.ok(slot.queueMidi(i, 0x90, 60, 1));
  assert.equal(slot.queueMidi(0, 0x90, 60, 1), false);
  assert.equal(slot.dropped, 1);
});

test("assets are staged by safe relative path only", () => {
  const { ex, st } = fakeExports();
  const inst = new InstrumentInstance(ex, 48000);
  inst.stageAsset("wavetables/a.wt", new Uint8Array(10));
  assert.equal(st.assets["wavetables/a.wt"], 10);
  for (const bad of ["", "/x", "../x", "a/../../x", "a\\b"]) {
    assert.equal(isSafeAssetPath(bad), false, bad);
    assert.throws(() => inst.stageAsset(bad, new Uint8Array(1)));
  }
});

test("the registry refuses a missing instrument or another ABI", () => {
  const scope = { webInstruments: { ok: { abi: WEB_INSTRUMENT_ABI_V1 }, old: { abi: 0x46574900 } } };
  assert.equal(findInstrument("ok", scope).abi, WEB_INSTRUMENT_ABI_V1);
  assert.throws(() => findInstrument("old", scope), /46574900.*46574901/);
  assert.throws(() => findInstrument("nope", scope), /registration module/);
});

const SURGE = process.env.SURGE_HEADLESS_DIR;
const PATCHES = process.env.SURGE_PATCHES;

test("a real instrument through the registry, a preset swap and offline rendering", { skip: !SURGE || !PATCHES }, async () => {
  await import(pathToFileURL(join(SURGE, "surge_headless.worklet.mjs")).href);
  const entry = findInstrument("surge-xt");
  const wasmModule = await WebAssembly.compile(await readFile(join(SURGE, "surge_headless.wasm")));
  const make = async (patch) => {
    const mod = await instantiateEmscripten(entry.create, wasmModule);
    const inst = new InstrumentInstance(mod, 48000);
    const t0 = performance.now();
    inst.loadPreset(await readFile(join(PATCHES, patch)));
    return { inst, loadMs: performance.now() - t0 };
  };
  const a = await make("Keys/Church.fxp");
  assert.match(a.inst.sourceInfo, /GPL-3\.0-or-later https:\/\/github\.com\/signalsandsorcery\/surge-wasm-headless [0-9a-f]{40}/);
  const slot = new InstrumentSlot();
  slot.swapTo(a.inst);
  const [l1] = renderOffline(slot, 48000, 0.5, (q, s) => q === 0 && s.queueMidi(0, 0x90, 60, 110));
  const rms = Math.sqrt(l1.reduce((acc, s) => acc + s * s, 0) / l1.length);
  assert.ok(rms > 1e-3, `audible (rms ${rms})`);
  const b = await make("Pads/Bell Pad.fxp");
  b.inst.midi(0x90, 60, 110);
  slot.swapTo(b.inst);
  const [l2] = renderOffline(slot, 48000, 0.5);
  assert.ok(l2.every(Number.isFinite));
  let jump = 0;
  for (let i = 1; i < 2048; i++) jump = Math.max(jump, Math.abs(l2[i] - l2[i - 1]));
  assert.ok(jump < 0.5, `no click at the swap (largest step ${jump})`);
  assert.equal(slot.takeRetired().length, 1);
  console.log(`preset load ${a.loadMs.toFixed(2)} ms and ${b.loadMs.toFixed(2)} ms`);
});

test("strings cross the ABI as UTF-8 without TextEncoder (absent in worklets)", () => {
  for (const text of ["", "Keys/Church.fxp", "wavetables/Ünïcode/→ 🎹.wav"]) {
    const bytes = utf8Encode(text);
    assert.deepEqual(bytes, new TextEncoder().encode(text));
    assert.equal(utf8Decode(bytes), text);
  }
});
