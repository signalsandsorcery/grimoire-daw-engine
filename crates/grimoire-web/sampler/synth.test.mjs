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
    /** Renders one block for each number that the browser gives. */
    at(frames) {
      return frames.flatMap(frame => {
        scope.currentFrame = frame;
        return this.render(1);
      });
    },
    send(type, notes) { player.port.onmessage({data: {type, notes}}); },
    render(blocks) {
      const pcm = [];
      for (let i = 0; i < blocks; i++) {
        channel.fill(0); // as the browser does
        right.fill(0);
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

/** A player with one note, from `startBeat` of a bar at 120 BPM. */
const playing = (startBeat) => {
  const player = host();
  player.command({type:'plan', revision:1, bpm:120, barBeats:4, loopBeats:4,
    notes:[{pitch:69, velocity:0.8, startBeat, durationBeats:3}]});
  player.command({type:'launch', revision:1, frame:0, beat:0});
  return player;
};
const blocks = numbers => numbers.map(n => n * 128);

test('a frame number that the browser repeats for new blocks neither repeats nor skips the sound', () => {
  const whole = playing(0).render(12);
  assert.ok(whole.some(x => x !== 0));
  assert.deepEqual(playing(0).at(blocks([0, 1, 2, 2, 4, 5, 6, 6, 6, 9, 10, 11])), whole);
});

test('a frame number that stays different is the time of the context, and the voice comes back to it', () => {
  // Beat 1 is frame 24000: 64 frames into block 187.
  const onset = numbers => {
    const heard = playing(1).at(blocks(numbers)).findIndex(x => x !== 0);
    assert.ok(heard >= 0);
    return numbers[heard >> 7] * 128 + (heard & 127);
  };
  const steady = onset(Array.from({length: 200}, (_, i) => i));
  assert.ok(steady >= 24000 && steady < 24003, String(steady));
  // The context was held up, and is further on than the blocks that were played.
  assert.equal(onset(Array.from({length: 150}, (_, i) => (i < 10 ? i : i + 60))), steady);
  // It stays one block behind.
  assert.equal(onset(Array.from({length: 200}, (_, i) => (i < 10 ? i : i - 1))), steady);
  assert.equal(onset(Array.from({length: 200}, (_, i) => (i < 10 ? i : i - 3))), steady);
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
