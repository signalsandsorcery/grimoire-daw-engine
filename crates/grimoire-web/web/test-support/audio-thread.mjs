// Test support (MIT): stands in for the AudioWorklet on its own thread. Plays rings through a RingCrossfader,
// one 128-frame quantum per 128/rate s, and reports retirements and per-ring underruns.
import { parentPort, workerData } from "node:worker_threads";

const { ringUrl, quanta, rate } = workerData;
const { AudioRing, RingCrossfader } = await import(ringUrl);
const xf = new RingCrossfader({ fadeFrames: 256, minStartFrames: 256 });
const rings = new Map();
const pending = [];
parentPort.on("message", (m) => pending.push(m));
const l = new Float32Array(128);
const r = new Float32Array(128);
const quantumMs = (128 / rate) * 1000;
const rms = [];
let maxJump = 0;
let prev = 0;
let maxLate = 0;
const start = performance.now();
for (let q = 0; q < quanta; q++) {
  while (performance.now() - start < q * quantumMs) await new Promise((res) => setImmediate(res));
  maxLate = Math.max(maxLate, performance.now() - start - q * quantumMs);
  while (pending.length) {
    const m = pending.shift();
    const ring = new AudioRing(m.ring);
    rings.set(m.id, ring);
    xf.switchTo(ring, m.id);
  }
  xf.render(l, r);
  let s = 0;
  for (let i = 0; i < 128; i++) {
    s += l[i] * l[i];
    maxJump = Math.max(maxJump, Math.abs(l[i] - prev));
    prev = l[i];
  }
  rms.push(Math.sqrt(s / 128));
  const retired = xf.takeRetired();
  if (retired.length) parentPort.postMessage({ type: "instrumentRingRetired", ids: [...retired] });
}
const underruns = {};
for (const [id, ring] of rings) underruns[id] = ring.underruns();
parentPort.postMessage({ type: "done", rms, underruns, maxJump, maxLateMs: maxLate });
