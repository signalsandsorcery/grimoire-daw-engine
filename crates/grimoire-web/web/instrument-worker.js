// Instrument Worker (MIT): runs one web instrument instance off the audio thread and renders it ahead into an
// Aethergate AudioRing, which the worklet plays. Preset loading (tens to hundreds of ms for some instruments)
// happens here, so the audio thread never waits for it.
//
// Start as a module Worker. Messages in:
//   { type: "start", ringUrl, registerUrl, slotUrl?, id, wasmModule, sampleRate, ring, events, preset?, assets?,
//     polyphony?, targetFrames? }
//       Imports the ring module and the instrument's registration module (by URL; this file never names an
//       instrument), creates the instance, loads the preset, fills the ring to targetFrames, replies
//       { type: "ready", sourceInfo, blockSize, instantiateMs, presetLoadMs }, then keeps the ring filled.
//   { type: "freeze", ..."start" fields without ring/events, seconds, events: [[frame, status, data1, data2]] }
//       Renders offline in this Worker and replies { type: "frozen", left, right, renderMs } (buffers
//       transferred). For bouncing a track without the audio thread.
//   { type: "stop" }   Closes the ring, frees the instance and ends the Worker.
// Errors reply { type: "error", message }; a trap while playing replies { type: "fault", message } and the
// instance stays silent.

let renderer = null;
let instance = null;
let ringObj = null;

async function createInstance(msg) {
  const slot = await import(msg.slotUrl || new URL("./instrument-slot.js", import.meta.url).href);
  await import(msg.registerUrl);
  const started = performance.now();
  const mod = await slot.instantiateEmscripten(slot.findInstrument(msg.id).create, msg.wasmModule);
  const inst = new slot.InstrumentInstance(mod, msg.sampleRate, { polyphony: msg.polyphony || 16 });
  const instantiateMs = performance.now() - started;
  for (const a of msg.assets || []) inst.stageAsset(a.path, new Uint8Array(a.bytes));
  if ((msg.assets || []).length) inst.refreshAssets();
  const t = performance.now();
  if (msg.preset) inst.loadPreset(new Uint8Array(msg.preset));
  return { slot, inst, instantiateMs, presetLoadMs: performance.now() - t };
}

async function start(msg) {
  const { AudioRing, EventRing, RingRenderer } = await import(msg.ringUrl);
  const { inst, instantiateMs, presetLoadMs } = await createInstance(msg);
  instance = inst;
  ringObj = new AudioRing(msg.ring);
  const events = msg.events ? new EventRing(msg.events) : null;
  let faulted = false;
  renderer = new RingRenderer({
    ring: ringObj,
    events,
    blockFrames: inst.block,
    targetFrames: msg.targetFrames || 512,
    render: (l, r) => {
      try {
        inst.renderBlock(l, r, 0);
      } catch (e) {
        if (!faulted) postMessage({ type: "fault", message: String(e && e.message ? e.message : e) });
        faulted = true;
      }
    },
    event: (status, d1, d2) => inst.midi(status, d1, d2),
  });
  renderer.fill();
  postMessage({ type: "ready", sourceInfo: inst.sourceInfo, blockSize: inst.block, instantiateMs, presetLoadMs });
  await renderer.run();
}

async function freeze(msg) {
  const { inst } = await createInstance(msg);
  const t = performance.now();
  const frames = Math.ceil(msg.seconds * msg.sampleRate);
  const blocks = Math.ceil(frames / inst.block);
  const left = new Float32Array(blocks * inst.block);
  const right = new Float32Array(blocks * inst.block);
  const evs = (msg.events || []).slice().sort((a, b) => a[0] - b[0]);
  let e = 0;
  for (let b = 0; b < blocks; b++) {
    const end = (b + 1) * inst.block;
    while (e < evs.length && evs[e][0] < end) {
      inst.midi(evs[e][1], evs[e][2], evs[e][3]);
      e++;
    }
    inst.renderBlock(left, right, b * inst.block);
  }
  inst.destroy();
  const l = left.slice(0, frames);
  const r = right.slice(0, frames);
  postMessage({ type: "frozen", left: l, right: r, renderMs: performance.now() - t }, [l.buffer, r.buffer]);
}

function stop() {
  if (renderer) renderer.stop();
  if (ringObj) ringObj.close();
  if (instance) instance.destroy();
  renderer = null;
  instance = null;
  close();
}

onmessage = (ev) => {
  const msg = ev.data || {};
  const fail = (e) => postMessage({ type: "error", message: String(e && e.stack ? e.stack : e) });
  if (msg.type === "start") start(msg).catch(fail);
  else if (msg.type === "freeze") freeze(msg).catch(fail);
  else if (msg.type === "stop") stop();
};
