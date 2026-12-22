# Grimoire Web sampler, synth and scene control

A small independent WASM target for the browser host. Scriptorium decodes the audio, Cantrips owns the voice pool and resampling, and an AudioWorklet delivers stereo PCM. No native host, filesystem, plug-in scan or engine server is required.

## Build and check

Check out the three repositories as siblings. This adapter was verified with [Cantrips 9a2ece9](https://github.com/signalsandsorcery/cantrips-audio-dsp/commit/9a2ece92ec07fac073b2a566895821f66172aacf) and [Scriptorium d74e510](https://github.com/signalsandsorcery/scriptorium-audio-media/commit/d74e510dd718389f8c87b694ec96a68b8d2f8448). The adapter also uses grimoire-core and grimoire-rpc in this repository, including the pinned Orrery dependency. The path dependencies use the local checkouts.

```sh
cd grimoire-daw-engine/crates/grimoire-web/sampler
rustup target add wasm32-unknown-unknown
cargo test --locked
cargo build --release --locked --target wasm32-unknown-unknown
node --test sampler.test.mjs synth.test.mjs
```

Serve `worklet.js` and `target/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm` from the same secure origin as the app. Use the MIME type `application/wasm`.

## Control and synth

Use a dedicated control instance for Grimoire JSON-RPC. Copy a UTF-8 request into the address returned by `rpc_input(length)` (up to 1 MiB, zero means refused). Read `rpc_length()` response bytes at the address from `rpc_dispatch()` before another call. Studio sends an ID-only snapshot on scene and track changes.

```json
{"jsonrpc":"2.0","id":1,"method":"studio.scene.launch","params":{"sceneId":"b","scenes":["a","b"],"tracks":[["kick","a"],["lead","b"]]}}
```

The result contains `activeTracks: ["lead"]`. Grimoire Core chooses scene membership separately from mute and solo. The snapshot adapter uses opaque strings while the full Web session uses numeric handles.

For a synth node pass `processorOptions: {module, synth: preset}` using Studio's WebSynthPreset fields. Use the same note messages as for pitched instruments. Rust handles absolute frame timing, polyphony, detune, envelopes, vibrato and filtering. The Cantrips synth can also render native mono buffers directly. A synth node requires no sample bytes. Keep JSON parsing off the audio thread.

## Host contract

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

Use unique unsigned 32-bit note IDs, MIDI keys, normalized velocities and absolute integer frames. Drums ignore pitch and note-off. Pitched notes transpose relative to the zone root and release at the end frame. Use a short scheduling lookahead. The queue caps pending events at 4096. Send `{type: 'reset'}` on stop or seek and `{type: 'dispose'}` before disconnecting a retired node. The processor supports 128-frame render quanta, 16 voices and output rates between 8 and 192 kHz. Handle processor errors in the host.
