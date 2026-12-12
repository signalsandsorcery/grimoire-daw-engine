const playBtn = document.getElementById("playBtn");
const stopBtn = document.getElementById("stopBtn");
const freqInput = document.getElementById("freqInput");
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
      appendLog("WASM AudioWorklet ready @ " + audioCtx.sampleRate + " Hz (COI=" + self.crossOriginIsolated + ")");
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
