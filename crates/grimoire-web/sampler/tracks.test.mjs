import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

const target = process.env.CARGO_TARGET_DIR || 'target';
const binary = await readFile(target + '/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm');
const worklet = await readFile(new URL('worklet.js', import.meta.url), 'utf8');
const preset = {
  osc1Type: 'sawtooth', osc2Type: 'triangle', osc2DetuneCents: 7, osc2OctaveOffset: 1, osc2Mix: 0.3,
  filterType: 'lowpass', filterFreqHz: 1900, filterQ: 1, filterEnvAmountHz: 500,
  attack: 0.004, decay: 0.1, sustain: 0.6, release: 0.08, gain: 0.4,
};

// One audio context: every node gets its own copy of the module, as a browser gives it.
function context() {
  let Processor;
  const made = [];
  const counted = { ...WebAssembly, RuntimeError: WebAssembly.RuntimeError,
    Instance: function (module) { const one = new WebAssembly.Instance(module); made.push(one); return one; } };
  const scope = {
    WebAssembly: counted, sampleRate: 48000, currentFrame: 0,
    AudioWorkletProcessor: class { port = { postMessage() {} }; },
    registerProcessor: (_, ctor) => { Processor = ctor; },
  };
  runInNewContext(worklet, scope);
  const nodes = [];
  return {
    made,
    add(options) {
      const player = new Processor({ processorOptions: { module: new WebAssembly.Module(binary), ...options } });
      const node = { player, out: [], send: (data) => player.port.onmessage({ data }) };
      nodes.push(node);
      return node;
    },
    render(blocks) {
      for (let i = 0; i < blocks; i++) {
        for (const node of nodes) {
          const pair = [new Float32Array(128), new Float32Array(128)];
          if (node.player.process([], [pair])) node.out.push(...pair[0]);
        }
        scope.currentFrame += 128;
      }
    },
  };
}

function wav(frames, hz) {
  const file = Buffer.alloc(44 + frames * 2);
  file.write('RIFF');
  file.writeUInt32LE(file.length - 8, 4);
  file.write('WAVEfmt ', 8);
  file.writeUInt32LE(16, 16);
  file.writeUInt16LE(1, 20);
  file.writeUInt16LE(1, 22);
  file.writeUInt32LE(48000, 24);
  file.writeUInt32LE(96000, 28);
  file.writeUInt16LE(2, 32);
  file.writeUInt16LE(16, 34);
  file.write('data', 36);
  file.writeUInt32LE(frames * 2, 40);
  for (let i = 0; i < frames; i++) file.writeInt16LE(Math.round(9000 * Math.sin(i * hz * Math.PI / 24000)), 44 + 2 * i);
  return Uint8Array.from(file).buffer;
}

const kinds = [
  { synth: preset }, { synth: { ...preset, osc1Type: 'square' } },
  { drums: true, zones: [{ low: 0, root: 60, high: 127, bytes: wav(9000, 70) }] },
  { drums: false, zones: [{ low: 0, root: 60, high: 127, bytes: wav(48000, 440) }] },
];
const plan = (node, k) => {
  node.send({ type: 'plan', revision: 1, bpm: 131, barBeats: 4, loopBeats: 1.5,
    notes: [0, 0.5, 0.75].map((startBeat, i) => ({ pitch: 48 + 5 * i + k % 7, velocity: 0.8, startBeat, durationBeats: 0.6 })) });
  node.send({ type: 'launch', revision: 1, frame: 64, beat: 0 });
};

test('40 tracks share 3 instances and each sounds as it does alone, while others load and leave', () => {
  const alone = kinds.map((kind, k) => {
    const one = context();
    const node = one.add(kind);
    plan(node, k);
    one.render(300);
    return node.out;
  });
  assert.ok(alone.every((out) => out.some((v) => Math.abs(v) > 0.05)));
  const all = context();
  const nodes = Array.from({ length: 40 }, (_, i) => all.add(kinds[i % 4]));
  assert.equal(all.made.length, 3);
  nodes.forEach((node, i) => plan(node, i % 4));
  const sizes = all.made.map((one) => one.exports.memory.buffer.byteLength);
  all.render(100);
  nodes[5].send({ type: 'dispose' });
  // Long samples: the memory of the room grows, and moves, under the tracks that play.
  for (let i = 0; i < 9; i++) all.add({ drums: false, zones: [{ low: 0, root: 60, high: 127, bytes: wav(400_000, 200) }] });
  assert.ok(all.made.some((one, i) => one.exports.memory.buffer.byteLength > (sizes[i] ?? Infinity)));
  all.render(200);
  nodes.forEach((node, i) => {
    const want = i === 5 ? alone[1].slice(0, 100 * 128) : alone[i % 4];
    assert.equal(node.out.length, want.length);
    assert.equal(node.out.findIndex((v, at) => v !== want[at]), -1, `track ${i} differs from this frame on`);
  });
});

test('a room is given up with its last track, and a broken one takes no new track', () => {
  const all = context();
  const [a, b] = [all.add(kinds[0]), all.add(kinds[1])];
  a.send({ type: 'dispose' });
  b.send({ type: 'dispose' });
  const c = all.add(kinds[0]);
  assert.equal(all.made.length, 2);
  c.player.api = { ...c.player.api, transport_process() { throw new WebAssembly.RuntimeError('unreachable'); } };
  plan(c, 0);
  assert.throws(() => all.render(1), /unreachable/);
  all.add(kinds[0]);
  assert.equal(all.made.length, 3);
});

test('sounds that come and go leave no memory behind', () => {
  const all = context();
  all.add(kinds[0]);
  const visit = () => all.add({ drums: false, zones: [{ low: 0, root: 60, high: 127, bytes: wav(400_000, 200) }] }).send({ type: 'dispose' });
  visit();
  visit();
  const size = all.made[0].exports.memory.buffer.byteLength;
  for (let i = 0; i < 20; i++) visit();
  assert.equal(all.made.length, 1);
  assert.equal(all.made[0].exports.memory.buffer.byteLength, size);
});
