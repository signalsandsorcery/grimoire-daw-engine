// Tests for instrument-host.js and instrument-worker.js. Run: node --test crates/grimoire-web/web/instrument-host.test.mjs
//
// Needs real files, so they are skipped unless set:
//   SURGE_HEADLESS_DIR   a surge-wasm-headless build directory (GPL; loaded at runtime only, never bundled)
//   SURGE_PATCHES        its factory patches directory
//   AETHERGATE_RING_JS   aethergate-web's js/render-ring.js (default: the sibling aethergate-audio-platform checkout)
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { Worker } from "node:worker_threads";

import { WorkerInstrumentHost } from "./instrument-host.js";
import { NodeWebWorker } from "./test-support/node-web-worker.mjs";

const here = (f) => new URL(f, import.meta.url);
const SURGE = process.env.SURGE_HEADLESS_DIR;
const PATCHES = process.env.SURGE_PATCHES;
const RING_JS =
  process.env.AETHERGATE_RING_JS ||
  fileURLToPath(here("../../../../aethergate-audio-platform/crates/aethergate-web/js/render-ring.js"));
const skip = !SURGE || !PATCHES || !existsSync(RING_JS) ? "set SURGE_HEADLESS_DIR, SURGE_PATCHES (and AETHERGATE_RING_JS)" : false;

async function setup() {
  const ringUrl = pathToFileURL(RING_JS).href;
  const ring = await import(ringUrl);
  const wasmModule = await WebAssembly.compile(await readFile(join(SURGE, "surge_headless.wasm")));
  const preset = async (p) => (await readFile(join(PATCHES, p))).buffer;
  return { ring, ringUrl, wasmModule, preset };
}

function makeHost(env, port) {
  return new WorkerInstrumentHost({
    ring: env.ring,
    ringUrl: env.ringUrl,
    port,
    workerUrl: here("./instrument-worker.js").href,
    registerUrl: pathToFileURL(join(SURGE, "surge_headless.worklet.mjs")).href,
    id: "surge-xt",
    wasmModule: env.wasmModule,
    sampleRate: 48000,
    createWorker: (url) => new NodeWebWorker(url),
    // Test machines run many test files at once; a deeper ring absorbs their scheduling stalls (browsers: 512).
    targetFrames: 2048,
  });
}

test("a preset change happens on a Worker: the sound being heard never runs dry", { skip }, async () => {
  const env = await setup();
  const audio = new Worker(fileURLToPath(here("./test-support/audio-thread.mjs")), {
    workerData: { ringUrl: env.ringUrl, quanta: 600, rate: 48000 }, // 1.6 s
  });
  const host = makeHost(env, { postMessage: (m) => audio.postMessage(m) });
  const done = new Promise((resolve) => {
    audio.on("message", (m) => (m.type === "done" ? resolve(m) : host.handleMessage(m)));
  });
  const first = await host.loadPreset(await env.preset("Keys/Church.fxp"));
  host.noteOn(60, 110);
  await new Promise((r) => setTimeout(r, 400));
  const second = await host.loadPreset(await env.preset("Pads/Bell Pad.fxp")); // while the note is held
  const report = await done;
  host.dispose();
  await audio.terminate();

  assert.equal(first.blockSize, 32);
  assert.match(first.sourceInfo, /GPL-3\.0-or-later/);
  assert.equal(report.underruns[first.id], 0, `Church ran dry (audio thread late by ${report.maxLateMs} ms)`);
  assert.equal(report.underruns[second.id], 0, "Bell Pad ran dry");
  const heard = (from, to) => Math.max(...report.rms.slice(from, to));
  assert.ok(heard(50, 140) > 0.01, "Church is heard after the note");
  assert.ok(heard(560, 600) > 0.005, "Bell Pad is heard at the end: the held note carried over");
  assert.ok(report.maxJump < 0.5, `no click: largest sample step ${report.maxJump}`);
  console.log(
    `swap: Church preset ${first.presetLoadMs.toFixed(1)} ms, Bell Pad ${second.presetLoadMs.toFixed(1)} ms on Workers; ` +
      `underruns 0/0; max step ${report.maxJump.toFixed(3)}; audio thread max late ${report.maxLateMs.toFixed(2)} ms`,
  );
});

test("freeze renders a preset offline on its own Worker", { skip }, async () => {
  const env = await setup();
  const host = makeHost(env, { postMessage() {} });
  const { left, right, renderMs } = await host.freeze(await env.preset("Keys/Church.fxp"), 1, [
    [0, 0x90, 60, 110],
    [24000, 0x80, 60, 0],
  ]);
  assert.equal(left.length, 48000);
  assert.equal(right.length, 48000);
  let peak = 0;
  for (const v of left) {
    assert.ok(Number.isFinite(v));
    peak = Math.max(peak, Math.abs(v));
  }
  assert.ok(peak > 0.05, `peak ${peak}`);
  console.log(`freeze: 1 s in ${renderMs.toFixed(1)} ms`);
});

test("a host refuses to start without SharedArrayBuffer isolation", () => {
  const saved = globalThis.crossOriginIsolated;
  globalThis.crossOriginIsolated = false;
  try {
    assert.throws(() => new WorkerInstrumentHost({}), /cross-origin-isolated/);
  } finally {
    if (saved === undefined) delete globalThis.crossOriginIsolated;
    else globalThis.crossOriginIsolated = saved;
  }
});

test("stop fades the instrument out, forgets held notes and discards a load in flight", async () => {
  const posted = [];
  const workers = [];
  const fakeRing = {
    ASAP: -1,
    createAudioRingBuffer: () => new SharedArrayBuffer(64),
    createEventRingBuffer: () => new SharedArrayBuffer(64),
    EventRing: class {
      push() {
        return true;
      }
    },
  };
  const host = new WorkerInstrumentHost({
    ring: fakeRing,
    port: { postMessage: (m) => posted.push(m) },
    workerUrl: "w.js",
    createWorker: () => {
      const w = { sent: [], postMessage: (m) => w.sent.push(m), terminate() {} };
      workers.push(w);
      return w;
    },
  });
  const loading = host.loadPreset(new ArrayBuffer(4));
  host.noteOn(60);
  host.stop();
  assert.deepEqual(posted, [{ type: "instrumentStop" }]);
  workers[0].onmessage({ data: { type: "ready" } });
  const r = await loading;
  assert.equal(r.superseded, true);
  assert.deepEqual(workers[0].sent.at(-1), { type: "stop" });
  assert.equal(host.held.size, 0);
  assert.equal(posted.length, 1, "a superseded load never reaches the worklet");
});
