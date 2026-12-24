# Grimoire Web transport, sampler, synth and scene control

A small independent WASM target for the browser host. Scriptorium decodes the audio, Cantrips owns the voice pool and resampling, and an AudioWorklet delivers stereo PCM. No native host, filesystem, plug-in scan or engine server is required.

## Build and check

Check out grimoire-daw-engine, [cantrips-audio-dsp](https://github.com/signalsandsorcery/cantrips-audio-dsp) and [scriptorium-audio-media](https://github.com/signalsandsorcery/scriptorium-audio-media) as siblings, each at its current main. The adapter also uses grimoire-core and grimoire-rpc in this repository, including the pinned Orrery dependency. The path dependencies use the local checkouts.

```sh
cd grimoire-daw-engine/crates/grimoire-web/sampler
rustup target add wasm32-unknown-unknown
cargo test --locked
RUSTFLAGS="--remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$(cd ../../../.. && pwd)=/src" \
  cargo build --release --locked --target wasm32-unknown-unknown
node --test sampler.test.mjs synth.test.mjs transport.test.mjs tracks.test.mjs
node transport-bench.mjs
node transport-bench.mjs --dense
```

The remapping keeps your folder names out of the file. Without it, panic messages carry the full path of every source file.

Serve `worklet.js` and `target/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm` from the same secure origin as the app. Use the MIME type `application/wasm`.

## Control and synth

Use a dedicated control instance for Grimoire JSON-RPC. Copy a UTF-8 request into the address returned by `rpc_input(length)` (up to 1 MiB, zero means refused). Read `rpc_length()` response bytes at the address from `rpc_dispatch()` before another call. Studio sends an ID-only snapshot on scene and track changes.

```json
{"jsonrpc":"2.0","id":1,"method":"studio.scene.launch","params":{"sceneId":"b","scenes":["a","b"],"tracks":[["kick","a"],["lead","b"]]}}
```

The result contains `activeTracks: ["lead"]`. Grimoire Core chooses scene membership separately from mute and solo. The snapshot adapter uses opaque strings while the full Web session uses numeric handles.

For a synth node pass `processorOptions: {module, synth: preset}` using Studio's WebSynthPreset fields. Use the same note messages as for pitched instruments. Rust handles absolute frame timing, polyphony, detune, envelopes, vibrato and filtering. The Cantrips synth can also render native mono buffers directly. A synth node requires no sample bytes. Keep JSON parsing off the audio thread.

## Several tracks in one instance

A browser refuses a page more than about 100 WebAssembly memories. So one instance can hold many tracks, each with its
own sampler, synth and transport. `track_add()` makes an empty track, selects it and returns its number (0 when full).
`track_select(track)` chooses the track every other call acts on. `track_remove(track)` frees it and its sounds. A client
that uses none of these plays track 0, as before.

`worklet.js` puts up to 16 nodes in one instance. Each node still is one track with its own output. The address of a
track's output holds for its life, but any call that needs more memory ends every `Float32Array` view of it: make the
view again when `memory.buffer` is another object.

## Looping playback

The Web host supplies a whole clip to each AudioWorklet. The shared Rust
`grimoire_core::transport::ClipTransport` converts absolute score positions into
integer sample frames. Web Audio supplies `currentFrame` for each 128-frame block.
The host never has to refill a lookahead queue for a repeating clip.

For clips stored with second-based bounds, call the optional control export
`transport_clip_beats(startSeconds, endSeconds, recordedBpm, lastOnsetBeat)`.
Pass the largest clip-relative attack position in quarter notes. The result
is the plan's `loopBeats` at any playback tempo. Missing or invalid bounds and
attacks that round onto the end use zero to infer whole bars. The function
needs no audio device and leaves active and pending plans untouched.

1. Wait for `{type: 'ready', transport: 1}`. Send one `plan` message per changed
   voice with a new revision, BPM, quarter notes per bar, loop length in quarter
   notes and a list of gates. Use a positive loop length for trailing rests or
   zero to infer whole bars. Send the same BPM to all voices.
2. Wait for `prepared` with the matching revision and `ok: true` from every
   changed voice. Choose one future block boundary in the context's frame domain.
   Send each voice `launch` with this frame, the corresponding absolute beat and
   the prepared revision. Use `tempoOnly: true` for continuous tempo changes.
   Unchanged clips then keep their voices, and held gates keep their musical ends.
3. Send `reset` to silence and invalidate a pending plan. For seeks, prepare again
   and launch at the new beat. Pitched notes still held there restart for their
   remaining duration. Drums skip past hits. Send `dispose` before retiring a node.

```js
node.port.postMessage({
  type: 'plan', revision: 1, bpm: 123.45, barBeats: 3.5, loopBeats: 7,
  notes: [{ pitch: 60, velocity: 0.8, startBeat: 0, durationBeats: 0.5 }],
});
// After every node acknowledges revision 1, compute this once for the group.
const frame = Math.ceil((ctx.currentTime + 0.03) * ctx.sampleRate / 128) * 128;
node.port.postMessage({ type: 'launch', revision: 1, frame, beat: 0 });
```

Times use 960,000,000 ticks per quarter note and millionths of a BPM.
Round each absolute position to the nearest frame with ties forward. Each block
owns `[currentFrame, currentFrame + 128)`. When Chrome repeats that number for a
new block, the voice counts on by itself until the number is right again. It
waits for a number that stays behind, and goes on where one is that is ahead.
Releases precede retriggers at the same frame, and coincident attacks keep submission order. Plans accept up to
4,096 notes. A rejected plan, render error or late command is reported to the
host. A late command skips elapsed attacks. A stalled UI can delay a new
command until it is sent, while an already launched loop keeps running.

The Node tests include independent integer-frame expectations for ten minutes
of 7/8 at 44.1 and 48 kHz. The optional benchmark times two warmed WASM instances
playing eight-note chords and drum hits. The dense mode measures 16, 32 and
64 simultaneous synth tracks at 48 and 96 kHz, each playing 16-note chords
with vibrato. Compare the p99 and maximum block time with the budget and
check the number of overruns. Both modes exclude browser mixing, message
handling, device latency and hardware underruns.

## Node setup and one-shot preview

Register the processor once per audio context. Create one node per active instrument and reuse it. A drum track has one zone covering 0 through 127. Pitched tracks can provide up to 32 disjoint inclusive zones. Each zone contains a complete WAV in an ArrayBuffer or Uint8Array, with a maximum of 4 MiB per input and 16 MiB decoded per node. Prepare before transport starts. Decoding happens during node setup, so creating large nodes during playback can interrupt other audio.

```js
await ctx.audioWorklet.addModule('./worklet.js');
const module = await WebAssembly.compileStreaming(fetch('./grimoire_web_sampler.wasm'));
const node = new AudioWorkletNode(ctx, 'grimoire-sampler', {
  numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [2],
  processorOptions: { module, drums: false, zones: [{low: 0, root: 60, high: 127, bytes}] }
});
node.connect(ctx.destination);
node.port.onmessage = ({data}) => {
  if (data.type !== 'ready') return;
  const frame = Math.ceil((ctx.currentTime + 0.1) * ctx.sampleRate);
  node.port.postMessage({type: 'notes', notes: [
    {id: 1, key: 64, velocity: 0.8, frame, end: frame + Math.round(ctx.sampleRate / 2)}
  ]});
};
```

Use unique unsigned 32-bit note IDs, MIDI keys, normalized velocities and absolute integer frames. Drums ignore pitch and note-off. Pitched notes transpose relative to the zone root and release at the end frame. Use these absolute-frame messages for individual auditions. Use the clip protocol for transport. The queue caps pending events at 4096. Send `{type: 'reset'}` on stop or seek and `{type: 'dispose'}` before disconnecting a retired node. The processor supports 128-frame render quanta, 16 voices and output rates between 8 and 192 kHz. Handle processor errors in the host.
