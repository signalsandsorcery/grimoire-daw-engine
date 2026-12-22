// Optional offline diagnostic. Run node transport-bench.mjs after a release WASM build.
// One synth and one drum node rendered serially. Excludes browser mixing, I/O and startup.
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { performance } from 'node:perf_hooks';

const target = process.env.CARGO_TARGET_DIR || 'target';
const binary = await readFile(target + '/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm');
const module = await WebAssembly.compile(binary);
const quantum = 128, bpm = 123.45, warmup = 1024, blocks = 8192;
const check = ok => { if (!ok) throw Error('WASM transport or render failed'); };

// Generated mono 16-bit kick, 150 ms at the output rate.
function loadDrum(api, rate) {
  check(api.init(rate, 1));
  const frames = rate * 0.15;
  const wav = Buffer.alloc(44 + frames * 2);
  wav.write('RIFF');
  wav.writeUInt32LE(wav.length - 8, 4);
  wav.write('WAVEfmt ', 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(rate, 24);
  wav.writeUInt32LE(rate * 2, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(frames * 2, 40);
  for (let i = 0; i < frames; i++) {
    const t = i / rate;
    wav.writeInt16LE(Math.round(26000 * Math.sin(2 * Math.PI * 70 * t) * Math.exp(-36 * t)), 44 + i * 2);
  }
  const ptr = api.input(wav.length);
  check(ptr);
  new Uint8Array(api.memory.buffer, ptr, wav.length).set(wav);
  check(api.add_zone(0, 60, 127));
}

function track(rate, beats, synth) {
  const api = new WebAssembly.Instance(module).exports;
  check(api.transport_init(rate, synth, !synth));
  if (synth) check(api.synth_init(rate, 2, 3, 7, 1, 0.3, 0, 1900, 1, 500,
    0.004, 0.1, 0.6, 0.08, 0.25, 4, 3));
  else loadDrum(api, rate);
  check(api.transport_plan(bpm, beats, beats));
  const keys = synth ? [36, 43, 48, 51, 55, 58, 62, 67] : [60];
  for (let beat = 0; beat < beats; beat += synth ? 0.5 : 0.25) {
    for (const key of keys) check(api.transport_note(key, 0.8, beat, synth ? 0.45 : 0.1));
  }
  check(api.transport_finalize());
  check(api.transport_start(0, 0));
  return api;
}

function measure(rate, beats) {
  const synth = track(rate, beats, true), drum = track(rate, beats, false);
  const memory = () => (synth.memory.buffer.byteLength + drum.memory.buffer.byteLength) / 1024;
  const times = new Float64Array(blocks);
  const budgetUs = quantum * 1e6 / rate;
  let frame = 0;
  function render() {
    check(synth.transport_process(frame) && synth.synth_render(frame));
    check(drum.transport_process(frame) && drum.render());
    frame += quantum;
  }
  for (let i = 0; i < warmup; i++) render();
  const initialKiB = memory();
  const start = process.cpuUsage();
  for (let i = 0; i < blocks; i++) {
    const before = performance.now();
    render();
    times[i] = (performance.now() - before) * 1000;
  }
  const { user, system } = process.cpuUsage(start);
  times.sort();
  const us = q => +times[Math.ceil(q * blocks) - 1].toFixed(2);
  return { rate, meter: beats === 3 ? '3/4' : '7/8', budgetUs: +budgetUs.toFixed(2),
    p50Us: us(0.5), p99Us: us(0.99), maxUs: us(1), overBudget: times.filter(t => t > budgetUs).length,
    processCpuMs: (user + system) / 1000, wasmKiB: memory(), growthKiB: memory() - initialKiB };
}

console.log('Offline WASM only. Timings vary with host load and provide no real-time or hardware guarantee.');
console.log({ node: process.version, host: process.platform + '/' + process.arch, quantum, bpm, warmup, blocks,
  wasmSha256: createHash('sha256').update(binary).digest('hex') });
console.table([44100, 48000].flatMap(rate => [3.5, 3].map(beats => measure(rate, beats))));
