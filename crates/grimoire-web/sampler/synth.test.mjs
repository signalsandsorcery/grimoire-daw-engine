import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

const target = process.env.CARGO_TARGET_DIR || 'target';
const module = await WebAssembly.compile(await readFile(target + '/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm'));
const worklet = await readFile(new URL('worklet.js', import.meta.url), 'utf8');

const preset = {
  osc1Type: 'sine', osc2Type: 'triangle', osc2DetuneCents: 0, osc2OctaveOffset: 1, osc2Mix: 0,
  filterType: 'lowpass', filterFreqHz: 6000, filterQ: 0.7, filterEnvAmountHz: 1000,
  attack: 0.002, decay: 0.01, sustain: 0.8, release: 0.004, gain: 0.4,
};

// The host supplies the frame clock and stereo output. No Web Audio oscillators
// or sampler data exist in this context.
function host(synth = preset) {
  let Processor;
  const events = [];
  const scope = {
    WebAssembly, sampleRate: 48000, currentFrame: 0,
    AudioWorkletProcessor: class { port = { postMessage: msg => events.push(msg.type) }; },
    registerProcessor: (name, ctor) => {
      assert.equal(name, 'grimoire-sampler');
      Processor = ctor;
    },
  };
  runInNewContext(worklet, scope);
  const player = new Processor({ processorOptions: { module, synth, zones: [], drums: false } });
  assert.deepEqual(events, ['ready']);
  const channel = new Float32Array(128);
  const right = new Float32Array(128);
  return {
    events,
    command(data) { player.port.onmessage({data}); },
    replay() {
      scope.currentFrame -= 128;
      channel.fill(NaN);
      right.fill(NaN);
      return this.render(1);
    },
    send(type, notes) { player.port.onmessage({data: {type, notes}}); },
    render(blocks) {
      const pcm = [];
      for (let i = 0; i < blocks; i++) {
        if (!player.process([], [[channel, right]])) return null;
        scope.currentFrame += 128;
        assert.deepEqual(channel, right);
        assert.ok(channel.every(Number.isFinite));
        pcm.push(...channel);
      }
      return pcm;
    },
  };
}

test('a second pull at the same audio frame reuses PCM without advancing the clip or synth', () => {
  const reference = host();
  const actual = host();
  for (const player of [reference, actual]) {
    player.command({type:'plan', revision:1, bpm:120, barBeats:4, loopBeats:4,
      notes:[{pitch:69, velocity:0.8, startBeat:0, durationBeats:1}]});
    player.command({type:'launch', revision:1, frame:0, beat:0});
  }
  const first = reference.render(1);
  assert.ok(first.some(x => x !== 0));
  assert.deepEqual(actual.render(1), first);
  assert.deepEqual(actual.replay(), first);
  assert.deepEqual(actual.render(3), reference.render(3));
  assert.deepEqual(actual.events, ['ready','prepared']);
  actual.send('reset');
  assert.ok(actual.replay().every(x => x === 0));
});

const note = {id: 1, key: 69, velocity: 0.8, frame: 47, end: 4847};
test('WASM starts A4 at its frame, releases and returns to silence', () => {
  const player = host();
  player.send('notes', [note]);
  const out = player.render(42);
  assert.ok(out.slice(0,47).every(v => v === 0));
  const crossings = out.slice(47,4847).filter((v,i,a) => i && a[i-1] <= 0 && v > 0);
  assert.equal(crossings.length, 44);
  const releaseFrames = Math.ceil(Math.fround(preset.release) * 48000);
  assert.ok(out.slice(note.end, note.end + releaseFrames).some(v => Math.abs(v) > 0.001));
  assert.ok(out.slice(note.end + releaseFrames).every(v => v === 0));
});

test('WASM uses the selected patch and resets active and future notes', () => {
  const lead = host({ ...preset, osc1Type: 'sawtooth', osc2Mix: 0.4, vibratoHz: 5, vibratoDepthCents: 8 });
  const sine = host();
  for (const player of [lead, sine]) player.send('notes', [{ ...note, id: 2, frame: 600 }, note]);
  const a = lead.render(4);
  const b = sine.render(4);
  assert.ok(a.some((v,i) => Math.abs(v-b[i]) > 0.01));
  lead.send('reset');
  assert.ok(lead.render(10).every(v => v === 0));
  lead.send('dispose');
  assert.equal(lead.render(1), null);
});

test('unsupported oscillator names reject the patch', () => {
  assert.throws(() => host({ ...preset, osc1Type: 'unknown' }), /Invalid synth preset/);
});
