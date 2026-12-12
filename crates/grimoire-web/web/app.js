import { formatTransport, linearToDbfs, meterFillRatio } from "/glyphwork.js";

const playBtn = document.getElementById("playBtn");
const stopBtn = document.getElementById("stopBtn");
const freqInput = document.getElementById("freqInput");
const gainSlider = document.getElementById("gainSlider");
const gainVal = document.getElementById("gainVal");
const muteChk = document.getElementById("muteChk");
const eqSlider = document.getElementById("eqSlider");
const eqVal = document.getElementById("eqVal");
const delaySlider = document.getElementById("delaySlider");
const delayVal = document.getElementById("delayVal");
const loadFamiliarBtn = document.getElementById("loadFamiliarBtn");
const loadVstBtn = document.getElementById("loadVstBtn");
const saveSnapBtn = document.getElementById("saveSnapBtn");
const loadSnapBtn = document.getElementById("loadSnapBtn");
const timelineBtn = document.getElementById("timelineBtn");
const midiBtn = document.getElementById("midiBtn");
const c4Btn = document.getElementById("c4Btn");
const recArmBtn = document.getElementById("recArmBtn");
const recCommitBtn = document.getElementById("recCommitBtn");
const genTrackBtn = document.getElementById("genTrackBtn");
const createSceneBtn = document.getElementById("createSceneBtn");
const freezeBtn = document.getElementById("freezeBtn");
const unfreezeBtn = document.getElementById("unfreezeBtn");
const pluginSelect = document.getElementById("pluginSelect");
const choosePluginBtn = document.getElementById("choosePluginBtn");
const statusEl = document.getElementById("status");
const transportReadout = document.getElementById("transportReadout");
const dbReadout = document.getElementById("dbReadout");
const peakMeter = document.getElementById("peakMeter");
const logEl = document.getElementById("log");

let audioCtx = null;
let workletNode = null;

function appendLog(line) {
  logEl.textContent += "\n" + line;
  logEl.scrollTop = logEl.scrollHeight;
}

async function ensureAudio() {
  if (audioCtx && workletNode) return;
  audioCtx = new AudioContext({ latencyHint: "interactive" });
  const wasmResp = await fetch("/grimoire_web.wasm");
  if (!wasmResp.ok) {
    throw new Error("Failed to fetch /grimoire_web.wasm (" + wasmResp.status + ")");
  }
  const wasmBytes = await wasmResp.arrayBuffer();
  await audioCtx.audioWorklet.addModule("/worklet.js");

  workletNode = new AudioWorkletNode(audioCtx, "grimoire-worklet", {
    numberOfInputs: 1,
    numberOfOutputs: 1,
    outputChannelCount: [2],
    processorOptions: { wasmBytes, sampleRate: audioCtx.sampleRate },
  });
  workletNode.port.onmessage = (ev) => {
    const msg = ev.data || {};
    if (msg.type === "meter") {
      const pk = msg.peak || 0;
      peakMeter.value = meterFillRatio(pk);
      dbReadout.textContent = linearToDbfs(pk).toFixed(1) + " dBFS";
    } else if (msg.type === "ready") {
      appendLog("Studio WASM AudioWorklet ready @ " + audioCtx.sampleRate + " Hz (COI=" + self.crossOriginIsolated + ")");
    } else if (msg.type === "plugin") {
      appendLog("SummonerWeb(" + msg.id + ") -> " + (msg.result === 1 ? "InWorkletWasm" : "Unavailable (graceful fallback)"));
    } else if (msg.type === "pluginLoaded") {
      appendLog("Dynamic external WASM plugin loaded: " + msg.id + " (ABI=" + msg.abi + ")");
    } else if (msg.type === "snapshot") {
      appendLog("Tapestry OPFS split-tx committed revision " + msg.revision);
    } else if (msg.type === "rpc") {
      appendLog("RPC: " + msg.response);
    } else if (msg.type === "error") {
      appendLog("Worklet error: " + msg.message);
    }
  };
  workletNode.connect(audioCtx.destination);
}

playBtn.addEventListener("click", async () => {
  try {
    await ensureAudio();
    if (audioCtx.state === "suspended") await audioCtx.resume();
    const freq = Number(freqInput.value) || 220;
    workletNode.port.postMessage({ type: "play", toneHz: freq });
    statusEl.textContent = "Playing " + freq + " Hz";
    transportReadout.textContent = formatTransport({ playing: true, bar: 1, beat: 1, bpm: 120 });
    appendLog("Play " + freq + " Hz");
  } catch (err) {
    statusEl.textContent = "Error";
    appendLog(String(err));
  }
});

stopBtn.addEventListener("click", () => {
  if (!workletNode) return;
  workletNode.port.postMessage({ type: "stop" });
  statusEl.textContent = "Stopped";
  appendLog("Stop");
});

gainSlider.addEventListener("input", () => {
  const v = Number(gainSlider.value);
  gainVal.textContent = v.toFixed(2);
  if (workletNode) workletNode.port.postMessage({ type: "gain", value: v });
});

muteChk.addEventListener("change", () => {
  if (workletNode) workletNode.port.postMessage({ type: "mute", value: muteChk.checked });
});

eqSlider.addEventListener("input", () => {
  const v = Number(eqSlider.value);
  eqVal.textContent = String(v);
  if (workletNode) workletNode.port.postMessage({ type: "eq", value: v });
});

delaySlider.addEventListener("input", () => {
  const v = Number(delaySlider.value);
  delayVal.textContent = v.toFixed(2);
  if (workletNode) workletNode.port.postMessage({ type: "delayMix", value: v });
});

loadFamiliarBtn.addEventListener("click", async () => {
  await ensureAudio();
  workletNode.port.postMessage({ type: "testPlugin", kind: 0, id: "familiar:gain" });
  try {
    const resp = await fetch("/plugins/familiar_gain.wasm");
    if (!resp.ok) throw new Error("HTTP " + resp.status);
    const wasmBytes = await resp.arrayBuffer();
    workletNode.port.postMessage({ type: "loadPluginWasm", id: "familiar:gain", wasmBytes, gain: 0.5 }, [wasmBytes]);
  } catch (err) {
    appendLog("Dynamic plugin fetch error: " + err.message);
  }
});

loadVstBtn.addEventListener("click", async () => {
  await ensureAudio();
  workletNode.port.postMessage({ type: "testPlugin", kind: 1, id: "vst3:native-only" });
});

const opfsWorker = typeof Worker !== "undefined" ? new Worker("/opfs-worker.js") : null;
let opfsReqId = 1;
function callOpfs(op, payload) {
  if (!opfsWorker) return Promise.reject(new Error("Web Worker unavailable"));
  return new Promise((resolve, reject) => {
    const id = opfsReqId++;
    const handler = (ev) => {
      if (ev.data && ev.data.id === id) {
        opfsWorker.removeEventListener("message", handler);
        ev.data.ok ? resolve(ev.data) : reject(new Error(ev.data.error));
      }
    };
    opfsWorker.addEventListener("message", handler);
    opfsWorker.postMessage({ id, op, filename: "session.json", payload });
  });
}

saveSnapBtn.addEventListener("click", async () => {
  await ensureAudio();
  workletNode.port.postMessage({ type: "saveSnapshot" });
  try {
    const snap = JSON.stringify({
      gain: Number(gainSlider.value),
      muted: muteChk.checked,
      eqHz: Number(eqSlider.value),
      delayMix: Number(delaySlider.value),
      toneHz: Number(freqInput.value),
    });
    const res = await callOpfs("write", snap);
    appendLog("Browser OPFS Worker wrote " + res.bytes + " bytes");
  } catch (err) {
    appendLog("Browser OPFS write note: " + err.message);
  }
});

loadSnapBtn.addEventListener("click", async () => {
  try {
    const res = await callOpfs("read");
    appendLog("Browser OPFS Worker read: " + res.payload);
  } catch (err) {
    appendLog("Browser OPFS read note: " + err.message);
  }
});

timelineBtn.addEventListener("click", () => sendRpc("studio.timeline.setup", { bars: 2, bpm: 120 }));

midiBtn.addEventListener("click", async () => {
  if (!navigator.requestMIDIAccess) {
    appendLog("WebMIDI not supported in this browser");
    return;
  }
  await ensureAudio();
  const access = await navigator.requestMIDIAccess();
  for (const input of access.inputs.values()) {
    input.onmidimessage = (m) => {
      const [status, key, vel] = m.data;
      const cmd = status & 0xf0;
      if (cmd === 0x90 && vel > 0) workletNode.port.postMessage({ type: "noteOn", key, velocity: vel });
      else if (cmd === 0x80 || (cmd === 0x90 && vel === 0)) workletNode.port.postMessage({ type: "noteOff", key });
    };
  }
  appendLog("WebMIDI connected (" + access.inputs.size + " inputs)");
});

c4Btn.addEventListener("mousedown", async () => {
  await ensureAudio();
  if (audioCtx.state === "suspended") await audioCtx.resume();
  workletNode.port.postMessage({ type: "noteOn", key: 60, velocity: 100 });
});
c4Btn.addEventListener("mouseup", () => {
  if (workletNode) workletNode.port.postMessage({ type: "noteOff", key: 60 });
});

recArmBtn.addEventListener("click", async () => {
  await ensureAudio();
  if (audioCtx.state === "suspended") await audioCtx.resume();
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    const src = audioCtx.createMediaStreamSource(stream);
    src.connect(workletNode);
    workletNode.port.postMessage({ type: "recordArm", armed: true });
    appendLog("Mic connected and armed for recording");
  } catch (err) {
    appendLog("Mic capture error: " + err.message);
  }
});

recCommitBtn.addEventListener("click", () => sendRpc("studio.record.commit", { name: "Mic Take" }));

let rpcId = 1;
async function sendRpc(method, params) {
  await ensureAudio();
  workletNode.port.postMessage({
    type: "rpc",
    json: JSON.stringify({ jsonrpc: "2.0", id: rpcId++, method, params }),
  });
}

genTrackBtn.addEventListener("click", () => sendRpc("studio.track.generate", { name: "Synth", toneHz: 330, pluginId: "familiar:gain" }));
createSceneBtn.addEventListener("click", async () => {
  await sendRpc("studio.scene.create", { name: "Chorus", tracks: [1, 2] });
  await sendRpc("studio.scene.launch", { sceneId: 1 });
});
freezeBtn.addEventListener("click", () => sendRpc("studio.track.freeze", { trackId: 1, frames: 2048 }));
unfreezeBtn.addEventListener("click", () => sendRpc("studio.track.unfreeze", { trackId: 1 }));
choosePluginBtn.addEventListener("click", () => sendRpc("studio.track.choose_plugin", { trackId: 1, pluginId: pluginSelect.value }));
