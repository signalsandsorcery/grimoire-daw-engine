import { formatTransport, linearToDbfs, meterFillRatio } from "/glyphwork.js";
import { WorkerInstrumentHost, parseSourceInfo } from "/instrument-host.js";
import { IdbPresetCache, PresetLibrary } from "/instrument-presets.js";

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
      settleRpc(msg.response);
    } else if (msg.type === "instrumentRingRetired") {
      if (surge.host) surge.host.handleMessage(msg);
    } else if (msg.type === "frozenPcm") {
      settleFreeze(msg);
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
      tracks: (await sendRpc("studio.track.list", {})).tracks,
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
    const saved = JSON.parse(res.payload);
    const track = (saved.tracks || []).find((t) => t.pluginId === "surge-xt-wasm" && t.presetId);
    if (track && surge.host && track.presetId !== surge.presetId) await choosePreset(track.presetId);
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
      if (surge.host) surge.host.midi(status, key, vel ?? 0);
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
const pendingRpc = new Map(); // id -> { resolve, reject }

/** Sends a studio JSON-RPC request to the engine; resolves with its result, rejects with its error. */
async function sendRpc(method, params) {
  await ensureAudio();
  const id = rpcId++;
  const reply = new Promise((resolve, reject) => pendingRpc.set(id, { resolve, reject }));
  workletNode.port.postMessage({
    type: "rpc",
    json: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
  });
  return reply;
}

function settleRpc(text) {
  let resp;
  try {
    resp = JSON.parse(text);
  } catch {
    return;
  }
  const waiter = pendingRpc.get(resp.id);
  if (!waiter) return;
  pendingRpc.delete(resp.id);
  if (resp.error) waiter.reject(new Error(resp.error.message || JSON.stringify(resp.error)));
  else waiter.resolve(resp.result);
}

// Buttons that do not use the reply: an engine error is already in the log.
const quiet = (p) => p.catch(() => {});

genTrackBtn.addEventListener("click", () => quiet(sendRpc("studio.track.generate", { name: "Synth", toneHz: 330, pluginId: "familiar:gain" })));
createSceneBtn.addEventListener("click", async () => {
  await quiet(sendRpc("studio.scene.create", { name: "Chorus", tracks: [1, 2] }));
  await quiet(sendRpc("studio.scene.launch", { sceneId: 1 }));
});
freezeBtn.addEventListener("click", () => quiet(sendRpc("studio.track.freeze", { trackId: 1, frames: 2048 })));
unfreezeBtn.addEventListener("click", () => quiet(sendRpc("studio.track.unfreeze", { trackId: 1 })));
choosePluginBtn.addEventListener("click", () => quiet(sendRpc("studio.track.choose_plugin", { trackId: 1, pluginId: pluginSelect.value })));

// ---- Surge XT: a web instrument track ------------------------------------------------------------------------
//
// The engine records the track, its plugin and its preset; the page renders the instrument. Each preset plays on
// its own Worker (instrument-host.js), so a preset change never stalls audio, and a freeze renders offline on
// another Worker. The instrument (GPL-3.0-or-later, signalsandsorcery/surge-wasm-headless) is fetched at runtime
// from the URLs the engine's plugin catalog gives; this page never bundles it.

const surgeTrackBtn = document.getElementById("surgeTrackBtn");
const surgeRole = document.getElementById("surgeRole");
const surgeCategory = document.getElementById("surgeCategory");
const surgeSearch = document.getElementById("surgeSearch");
const surgePreset = document.getElementById("surgePreset");
const surgeShuffleBtn = document.getElementById("surgeShuffleBtn");
const surgeHoldBtn = document.getElementById("surgeHoldBtn");
const surgeFreezeBtn = document.getElementById("surgeFreezeBtn");
const surgeUnfreezeBtn = document.getElementById("surgeUnfreezeBtn");
const surgeStatus = document.getElementById("surgeStatus");
const instrumentLicenseBadge = document.getElementById("instrumentLicenseBadge");
const instrumentNoticeLicense = document.getElementById("instrumentNoticeLicense");
const instrumentSourceLink = document.getElementById("instrumentSourceLink");
const instrumentSourceInfoText = document.getElementById("instrumentSourceInfoText");
const footerLicenseBadge = document.getElementById("footerLicenseBadge");
const footerSourceLink = document.getElementById("footerSourceLink");
const footerSourceInfoText = document.getElementById("footerSourceInfoText");

const surge = { trackId: 0, host: null, lib: null, presetId: null, generation: 0, presetBytes: null, assets: [] };
const pendingFreeze = new Map(); // requestId -> resolve
let freezeId = 1;

function settleFreeze(msg) {
  const done = pendingFreeze.get(msg.requestId);
  if (done) {
    pendingFreeze.delete(msg.requestId);
    done(msg);
  }
}

function setSurgeStatus(text) {
  surgeStatus.textContent = text;
  appendLog("Surge: " + text);
}

function updateSourceDisclosure(sourceInfo) {
  const parsed = parseSourceInfo(sourceInfo, {
    license: "GPL-3.0-or-later",
    sourceUrl: "https://github.com/signalsandsorcery/surge-wasm-headless",
  });
  const lic = parsed.license || "Open Source";
  const text = parsed.raw || "Not yet instantiated";
  const href = parsed.sourceUrl || "https://signalsandsorcery.com/open-source-notices/";
  const label = parsed.commit ? `Corresponding Source (${parsed.commit.slice(0, 12)})` : "Corresponding Source";
  if (instrumentLicenseBadge) instrumentLicenseBadge.textContent = lic;
  if (instrumentNoticeLicense) instrumentNoticeLicense.textContent = lic;
  if (footerLicenseBadge) footerLicenseBadge.textContent = lic;
  if (instrumentSourceInfoText) instrumentSourceInfoText.textContent = text;
  if (footerSourceInfoText) footerSourceInfoText.textContent = text;
  if (instrumentSourceLink) {
    instrumentSourceLink.href = href;
    instrumentSourceLink.textContent = label;
  }
  if (footerSourceLink) {
    footerSourceLink.href = href;
    footerSourceLink.textContent = label;
  }
}

function fillCategorySelect() {
  if (!surge.lib || !surgeCategory) return;
  const role = surgeRole.value || undefined;
  const keep = surgeCategory.value;
  const cats = surge.lib.categories({ role });
  surgeCategory.replaceChildren(
    new Option("any category", ""),
    ...cats.map(([c, n]) => new Option(`${c} (${n})`, c)),
  );
  surgeCategory.value = keep && cats.some(([c]) => c === keep) ? keep : "";
}

function fillPresetSelect() {
  const role = surgeRole.value || undefined;
  const category = (surgeCategory && surgeCategory.value) || undefined;
  const query = (surgeSearch && surgeSearch.value) || undefined;
  const matches = surge.lib.list({ role, category, query });
  if (matches.length === 0) {
    const empty = new Option("no matching presets", "");
    empty.disabled = true;
    surgePreset.replaceChildren(empty);
    return;
  }
  surgePreset.replaceChildren(
    ...matches.map((p) => new Option(`${p.name} (${p.category})`, p.id, false, p.id === surge.presetId)),
  );
}

/** createTrack({ loadSynth: true }): a new engine track playing Surge XT, with a first preset loaded. */
async function createSurgeTrack() {
  await ensureAudio();
  if (audioCtx.state === "suspended") await audioCtx.resume();
  if (!self.crossOriginIsolated) {
    throw new Error("Surge tracks need a cross-origin-isolated page (COOP/COEP): open it from grimoire-web-serve");
  }
  const made = await sendRpc("studio.track.generate", { name: "Surge XT", pluginId: "surge-xt-wasm" });
  const info = made.instrument;
  if (!info) throw new Error(`plugin ${made.pluginId} is not a web instrument`);
  if (!surge.host) {
    const ringUrl = new URL("/lib/render-ring.js", location.href).href;
    await audioCtx.audioWorklet.addModule(ringUrl);
    const [ring, wasmModule] = await Promise.all([
      import(ringUrl),
      WebAssembly.compileStreaming(fetch(info.moduleUrl)),
    ]);
    surge.lib = new PresetLibrary({ manifestUrl: info.presetManifestUrl, cache: new IdbPresetCache() });
    await surge.lib.load();
    surgeRole.replaceChildren(new Option("any role", ""), ...surge.lib.roles().map(([r, n]) => new Option(`${r} (${n})`, r)));
    fillCategorySelect();
    surge.host = new WorkerInstrumentHost({
      ring,
      ringUrl,
      port: workletNode.port,
      workerUrl: new URL("/instrument-worker.js", location.href).href,
      slotUrl: new URL("/instrument-slot.js", location.href).href,
      registerUrl: new URL(info.registerUrl, location.href).href,
      id: info.instrumentId,
      wasmModule,
      sampleRate: audioCtx.sampleRate,
      onFault: (m) => setSurgeStatus("instrument fault: " + m),
      onSourceInfo: updateSourceDisclosure,
    });
  }
  surge.trackId = made.trackId;
  surge.presetId = null;
  fillPresetSelect();
  setSurgeStatus(`track ${made.trackId} ready`);
  const first = surge.lib.pickDefault({
    role: surgeRole.value || "pad",
    category: (surgeCategory && surgeCategory.value) || undefined,
    query: (surgeSearch && surgeSearch.value) || undefined,
  });
  if (first) await choosePreset(first.id);
}

/** Records the choice in the engine, fetches the preset (cache first) and crossfades to it on a new Worker. */
async function choosePreset(presetId) {
  if (!presetId || !surge.host) return;
  const { generation } = await sendRpc("studio.track.choose_preset", { trackId: surge.trackId, presetId });
  surge.generation = generation;
  const t0 = performance.now();
  const { entry, preset, assets } = await surge.lib.fetchPreset(presetId);
  if (generation !== surge.generation) return; // a later choice won
  const ready = await surge.host.loadPreset(preset, { assets });
  if (ready.superseded || generation !== surge.generation) return;
  surge.presetId = presetId;
  surge.presetBytes = preset;
  surge.assets = assets;
  fillPresetSelect();
  surgePreset.value = presetId;
  const total = (performance.now() - t0).toFixed(0);
  setSurgeStatus(`${entry.name} (${entry.category}) on track ${surge.trackId}: loaded in ${total} ms`);
}

/** ❄ Freeze: renders a 2-bar phrase of the current preset offline into the track's stem, then stops the synth. */
async function freezeSurgeTrack() {
  if (!surge.host || !surge.presetBytes) return;
  const rate = audioCtx.sampleRate;
  const beat = rate / 2; // 120 BPM
  const events = [];
  [60, 64, 67, 72, 67, 64, 60, 55].forEach((key, i) => {
    events.push([Math.round(i * beat), 0x90, key, 100], [Math.round((i + 0.9) * beat), 0x80, key, 0]);
  });
  setSurgeStatus("freezing…");
  const { left, right, renderMs } = await surge.host.freeze(surge.presetBytes, 4, events, { assets: surge.assets });
  const requestId = freezeId++;
  const stored = new Promise((resolve) => pendingFreeze.set(requestId, resolve));
  workletNode.port.postMessage({ type: "freezePcm", trackId: surge.trackId, left, right, requestId }, [
    left.buffer,
    right.buffer,
  ]);
  const { frames } = await stored;
  if (frames < 0) throw new Error("the engine refused the freeze");
  surge.host.stop();
  setSurgeStatus(`❄ frozen: ${frames} frames rendered in ${renderMs.toFixed(0)} ms (press Play to hear the stem)`);
}

async function unfreezeSurgeTrack() {
  if (!surge.host) return;
  await sendRpc("studio.track.unfreeze", { trackId: surge.trackId });
  if (surge.presetId) await choosePreset(surge.presetId);
}

const surgeAction = (fn) => async () => {
  try {
    await fn();
  } catch (err) {
    setSurgeStatus("error: " + (err.message || err));
  }
};
surgeTrackBtn.addEventListener("click", surgeAction(createSurgeTrack));
surgePreset.addEventListener("change", surgeAction(() => choosePreset(surgePreset.value)));
surgeRole.addEventListener("change", () => {
  if (!surge.lib) return;
  fillCategorySelect();
  fillPresetSelect();
});
if (surgeCategory) surgeCategory.addEventListener("change", () => surge.lib && fillPresetSelect());
if (surgeSearch) surgeSearch.addEventListener("input", () => surge.lib && fillPresetSelect());
surgeShuffleBtn.addEventListener(
  "click",
  surgeAction(async () => {
    const pick =
      surge.lib &&
      surge.lib.shuffle({
        role: surgeRole.value || undefined,
        category: (surgeCategory && surgeCategory.value) || undefined,
        query: (surgeSearch && surgeSearch.value) || undefined,
        exclude: surge.presetId,
      });
    if (pick) await choosePreset(pick.id);
    else setSurgeStatus("no matching presets to shuffle");
  }),
);
surgeFreezeBtn.addEventListener("click", surgeAction(freezeSurgeTrack));
surgeUnfreezeBtn.addEventListener("click", surgeAction(unfreezeSurgeTrack));
surgeHoldBtn.addEventListener("mousedown", () => surge.host && surge.host.noteOn(60, 100));
surgeHoldBtn.addEventListener("mouseup", () => surge.host && surge.host.noteOff(60));
surgeHoldBtn.addEventListener("mouseleave", () => surge.host && surge.host.noteOff(60));
