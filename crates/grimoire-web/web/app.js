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
const statusEl = document.getElementById("status");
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
    numberOfInputs: 0,
    numberOfOutputs: 1,
    outputChannelCount: [2],
    processorOptions: { wasmBytes, sampleRate: audioCtx.sampleRate },
  });
  workletNode.port.onmessage = (ev) => {
    const msg = ev.data || {};
    if (msg.type === "meter") {
      peakMeter.value = msg.peak || 0;
    } else if (msg.type === "ready") {
      appendLog("Studio WASM AudioWorklet ready @ " + audioCtx.sampleRate + " Hz (COI=" + self.crossOriginIsolated + ")");
    } else if (msg.type === "plugin") {
      appendLog("SummonerWeb(" + msg.id + ") -> " + (msg.result === 1 ? "InWorkletWasm" : "Unavailable (graceful fallback)"));
    } else if (msg.type === "snapshot") {
      appendLog("Tapestry OPFS split-tx committed revision " + msg.revision);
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
});

loadVstBtn.addEventListener("click", async () => {
  await ensureAudio();
  workletNode.port.postMessage({ type: "testPlugin", kind: 1, id: "vst3:native-only" });
});

saveSnapBtn.addEventListener("click", async () => {
  await ensureAudio();
  workletNode.port.postMessage({ type: "saveSnapshot" });
});
