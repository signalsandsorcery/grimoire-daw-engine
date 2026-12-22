import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';

const target = process.env.CARGO_TARGET_DIR || 'target';
const binary = await readFile(target + '/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm');
const module = await WebAssembly.compile(binary);
const quantum = 128;

// A single nonzero frame at the device rate, with no resampling or attack.
// A second trigger at the same frame would double its amplitude.
function impulseSampler(rate) {
  const api = new WebAssembly.Instance(module).exports;
  assert.equal(api.transport_init(rate, 0, 1), 1);
  assert.equal(api.init(rate, 1), 1);
  const wav = Buffer.alloc(46);
  wav.write('RIFF');
  wav.writeUInt32LE(38, 4);
  wav.write('WAVEfmt ', 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(rate, 24);
  wav.writeUInt32LE(rate * 2, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(2, 40);
  wav.writeInt16LE(16384, 44);
  const addr = api.input(wav.length);
  assert.ok(addr);
  new Uint8Array(api.memory.buffer, addr, wav.length).set(wav);
  assert.equal(api.add_zone(0, 60, 127), 1);
  return api;
}

function start(api, frame, bpm, beats, notes, seek = 0) {
  assert.equal(api.transport_plan(bpm, beats, beats), 1);
  for (const beat of notes) {
    assert.equal(api.transport_note(60, 1, beat, 0.0625), 1);
  }
  assert.equal(api.transport_start(frame, seek), 1);
}

// Compare *every* rendered stereo sample to the expected dry PCM. Neither
// timestamps posted by the engine nor analyser snapshots can satisfy this.
function verify(api, from, frames, expected) {
  let pcm;
  let next = 0;
  for (let block = from; block < from + frames; block += quantum) {
    assert.equal(api.transport_process(block), 1);
    const ptr = api.render();
    assert.ok(ptr);
    pcm ??= new Float32Array(api.memory.buffer, ptr, quantum * 2);
    assert.equal(pcm.buffer, api.memory.buffer);
    assert.equal(pcm.byteOffset, ptr);
    for (let i = 0; i < quantum && block + i < from + frames; i++) {
      const at = block + i;
      const wanted = at === expected[next] ? 0.5 : 0;
      if (pcm[i] !== wanted || pcm[i + quantum] !== wanted) {
        assert.fail(`frame ${at}: expected ${wanted} in both channels, got ${pcm[i]}, ${pcm[i + quantum]}`);
      }
      if (wanted) next++;
    }
  }
  assert.equal(next, expected.length);
}

for (const rate of [44100, 48000]) {
  test(`clip rests survive a tempo edit without shifting the next hit at ${rate} Hz`, () => {
    const api = impulseSampler(rate);
    const beats = api.transport_clip_beats(2, 5.5, 120, 0);
    assert.equal(beats, 7);
    assert.equal(api.transport_plan(90, 3.5, beats), 1);
    assert.equal(api.transport_note(60, 1, 0, 0.0625), 1);
    assert.equal(api.transport_start(0, 0), 1);
    const wrap = rate * 14 / 3;
    verify(api, 0, wrap + quantum, [0, wrap]);
  });

  test(`drum onsets across render boundaries and loop wrap at ${rate} Hz`, () => {
    const api = impulseSampler(rate);
    const offsets = [0, 1, 63, 127, 128, 129];
    const beats = offsets.map(frame => frame * 2 / rate);
    const origin = 2 ** 32 + quantum;
    start(api, origin, 120, 4, beats);
    const expected = [0, 1, 2].flatMap(loop =>
      offsets.map(offset => origin + loop * rate * 2 + offset));
    verify(api, origin - quantum, 4 * rate + 4 * quantum, expected);
  });

  test(`clear cancels upcoming hits and seek restarts at the requested beat at ${rate} Hz`, () => {
    const api = impulseSampler(rate);
    const beats = [0, 1, 2.5, 3];
    start(api, 0, 120, 3.5, beats);
    verify(api, 0, quantum, [0]);
    api.transport_clear();
    const restart = Math.ceil(rate / quantum) * quantum;
    verify(api, quantum, restart - quantum, []);
    start(api, restart, 120, 3.5, beats, 2.5);
    verify(api, restart, rate + quantum, [0, 1, 2, 4].map(n => restart + n * rate / 4));
  });

  test(`tempo replacement keeps only the old plan before its activation at ${rate} Hz`, () => {
    const api = impulseSampler(rate);
    start(api, 0, 120, 4, [0, 128, 255, 256, 257, 258].map(i => i * 2 / rate));
    verify(api, 0, quantum, [0]);
    start(api, 256, 60, 4, [1 / rate, 0.5]);
    verify(api, quantum, rate, [128, 255, 257, 256 + rate / 2]);
    assert.equal(api.transport_late_frames(), 0);
  });

  test(`ten minutes of 7/8 at 123.45 BPM, no drift at ${rate} Hz`, () => {
    const api = impulseSampler(rate);
    const frames = 600 * rate;
    const eighthsOfBeat = [0, 1, 6, 22, 27];
    start(api, 0, 123.45, 3.5, eighthsOfBeat.map(n => n / 8));
    // Independent rational oracle. Convert each absolute musical position
    // once and round half forward. Never accumulate rounded loop lengths.
    const expected = [];
    const denominator = 12345n * 8n;
    outer: for (let base = 0; ; base += 28) {
      for (const offset of eighthsOfBeat) {
        const numerator = BigInt(base + offset) * 6000n * BigInt(rate);
        const frame = Number((numerator + denominator / 2n) / denominator);
        if (frame >= frames) break outer;
        expected.push(frame);
      }
    }
    verify(api, 0, frames, expected);
  });
}

test('synth gate and release match direct absolute-frame scheduling sample for sample', () => {
  function synth() {
    const api = new WebAssembly.Instance(module).exports;
    assert.equal(api.transport_init(48000, 1, 0), 1);
    const ptr = api.synth_init(48000, 0, 1, 7, 1, 0.3, 0, 1900, 1, 500,
      0.004, 0.1, 0.6, 0.002, 0.4, 4, 3);
    assert.ok(ptr);
    return { api, pcm: new Float32Array(api.memory.buffer, ptr, quantum) };
  }
  const reference = synth();
  const track = synth();
  // At 120 BPM one sixteenth of a quarter note lasts 1,500 frames.
  start(track.api, 47, 120, 4, [0, 63 / 24000]);
  assert.equal(reference.api.synth_schedule(1, 60, 1, 47, 1547), 1);
  assert.equal(reference.api.synth_schedule(2, 60, 1, 110, 1610), 1);
  let heard = false;
  for (let frame = 0; frame < 2048; frame += quantum) {
    assert.equal(track.api.transport_process(frame), 1);
    assert.equal(track.api.synth_render(frame), 1);
    assert.equal(reference.api.synth_render(frame), 1);
    assert.deepEqual(track.pcm, reference.pcm);
    heard ||= track.pcm.some(value => Math.abs(value) > 0.001);
  }
  assert.ok(heard);
  assert.ok(track.pcm.every(value => value === 0));
});
