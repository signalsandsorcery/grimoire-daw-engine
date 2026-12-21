# Grimoire Web sampler

A small independent WASM target for the browser host. Scriptorium decodes the audio, Cantrips owns the voice pool and resampling, and an AudioWorklet delivers stereo PCM. No native host, filesystem, plug-in scan or engine server is required.

## Build and check

Check out the three repositories as siblings. This adapter was verified with [Cantrips 7cca46b](https://github.com/signalsandsorcery/cantrips-audio-dsp/commit/7cca46b24a6a3fa3d413a3f8bc65863e74ddd68d) and [Scriptorium d74e510](https://github.com/signalsandsorcery/scriptorium-audio-media/commit/d74e510dd718389f8c87b694ec96a68b8d2f8448). The independent workspace resolves only those two components and libm. The path dependencies use the local checkouts.

```sh
cd grimoire-daw-engine/crates/grimoire-web/sampler
rustup target add wasm32-unknown-unknown
cargo test --locked
cargo build --release --locked --target wasm32-unknown-unknown
node --test sampler.test.mjs
```

Serve `worklet.js` and `target/wasm32-unknown-unknown/release/grimoire_web_sampler.wasm` from the same secure origin as the app. Use the MIME type `application/wasm`.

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
