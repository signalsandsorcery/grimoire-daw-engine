import {
  downsamplePeaks,
  formatTransport,
  linearToDbfs,
  meterFillRatio,
  triggerPadStatus,
} from "/glyphwork.js";
import { createWebSaasBridge } from "/studio-bridge.js";
import { WorkerInstrumentHost } from "/instrument-host.js";
import { IdbPresetCache, PresetLibrary } from "/instrument-presets.js";

const SURGE_PLUGIN_ID = "surge-xt-wasm";

const personaSelect = document.getElementById("personaSelect");
const authBadge = document.getElementById("authBadge");
const saveStatusBadge = document.getElementById("saveStatusBadge");
const projectSelect = document.getElementById("projectSelect");
const newProjectTitle = document.getElementById("newProjectTitle");
const createProjectBtn = document.getElementById("createProjectBtn");
const saveProjectBtn = document.getElementById("saveProjectBtn");
const exportWavBtn = document.getElementById("exportWavBtn");
const playBtn = document.getElementById("playBtn");
const stopBtn = document.getElementById("stopBtn");
const bpmInput = document.getElementById("bpmInput");
const transportReadout = document.getElementById("transportReadout");
const peakMeter = document.getElementById("peakMeter");
const dbReadout = document.getElementById("dbReadout");
const midiBtn = document.getElementById("midiBtn");
const c4Btn = document.getElementById("c4Btn");
const recArmBtn = document.getElementById("recArmBtn");
const recCommitBtn = document.getElementById("recCommitBtn");
const loadPluginWasmBtn = document.getElementById("loadPluginWasmBtn");
const sceneNameInput = document.getElementById("sceneNameInput");
const createSceneBtn = document.getElementById("createSceneBtn");
const sceneList = document.getElementById("sceneList");
const eqSlider = document.getElementById("eqSlider");
const eqVal = document.getElementById("eqVal");
const delaySlider = document.getElementById("delaySlider");
const delayVal = document.getElementById("delayVal");
const pluginSelect = document.getElementById("pluginSelect");
const choosePluginBtn = document.getElementById("choosePluginBtn");
const trackNameInput = document.getElementById("trackNameInput");
const trackHzInput = document.getElementById("trackHzInput");
const genTrackBtn = document.getElementById("genTrackBtn");
const trackList = document.getElementById("trackList");
const setupTimelineBtn = document.getElementById("setupTimelineBtn");
const audioUploadInput = document.getElementById("audioUploadInput");
const waveformCanvas = document.getElementById("waveformCanvas");
const revisionList = document.getElementById("revisionList");
const logEl = document.getElementById("log");

let currentDetail = null;

function appendLog(msg) {
  logEl.textContent += "\n" + msg;
  logEl.scrollTop = logEl.scrollHeight;
}

const bridge = createWebSaasBridge({
  onLog: appendLog,
  onMeter: (pk) => {
    peakMeter.value = meterFillRatio(pk);
    dbReadout.textContent = `${linearToDbfs(pk).toFixed(1)} dBFS`;
  },
  onWorkletMessage: (msg) => {
    if (msg.type === "instrumentRingRetired" && surge.host) surge.host.handleMessage(msg);
    else if (msg.type === "instrumentFault") setSurgeStatus("instrument fault: " + msg.message);
  },
});

function drawWaveform(buckets) {
  const ctx = waveformCanvas.getContext("2d");
  const w = waveformCanvas.width;
  const h = waveformCanvas.height;
  ctx.clearRect(0, 0, w, h);
  ctx.fillStyle = "#0b0d12";
  ctx.fillRect(0, 0, w, h);
  if (!buckets || buckets.length === 0) return;

  const step = w / buckets.length;
  ctx.fillStyle = "#5271ff";
  for (let i = 0; i < buckets.length; i++) {
    const b = buckets[i];
    const yMax = ((1 - b.max) * 0.5) * h;
    const yMin = ((1 - b.min) * 0.5) * h;
    ctx.fillRect(i * step, yMax, Math.max(1, step - 1), Math.max(2, yMin - yMax));
  }
}

function renderSynthPreviewWaveform(hz = 220) {
  const preview = new Float32Array(2048);
  for (let i = 0; i < preview.length; i++) {
    preview[i] = 0.6 * Math.sin((i * hz * Math.PI * 2) / 48000);
  }
  drawWaveform(downsamplePeaks(preview, 96));
}

function renderState(detail) {
  currentDetail = detail;
  bridge.setActiveProject(detail.meta.id);
  saveStatusBadge.textContent = `Saved · Gen ${detail.meta.current_generation}`;
  bpmInput.value = String(detail.project.bpm);
  transportReadout.textContent = formatTransport({
    playing: false,
    bar: 1,
    beat: 1,
    bpm: Number(detail.project.bpm) || 120,
  });

  eqSlider.value = String(detail.mixer_graph.master_eq_hz);
  eqVal.textContent = `${Math.round(detail.mixer_graph.master_eq_hz)} Hz`;
  delaySlider.value = String(detail.mixer_graph.master_delay_mix);
  delayVal.textContent = Number(detail.mixer_graph.master_delay_mix).toFixed(2);

  sceneList.innerHTML = "";
  for (const sc of detail.scenes.scenes) {
    const status = triggerPadStatus(
      String(sc.id),
      detail.project.active_scene_id != null ? String(detail.project.active_scene_id) : undefined,
      null
    );
    const btn = document.createElement("button");
    btn.className = status === "active" ? "pad active" : "pad";
    btn.textContent = `${sc.name} (#${sc.id})`;
    btn.dataset.sceneId = String(sc.id);
    btn.addEventListener("click", async () => {
      const res = await bridge.tools.execute("launch_scene", { sceneId: sc.id });
      renderState(res.detail);
      await refreshRevisions();
      appendLog(`Launched scene '${sc.name}'`);
    });
    sceneList.appendChild(btn);
  }

  trackList.innerHTML = "";
  for (const tr of detail.mixer_graph.tracks) {
    const row = document.createElement("div");
    row.className = "track-row";
    const meta = document.createElement("div");
    meta.className = "track-meta";
    meta.innerHTML = `<strong>${tr.name}</strong>
      <span class="pill">#${tr.id} · ${Math.round(tr.tone_hz)} Hz</span>
      <span class="pill">${tr.plugin_id}</span>
      ${tr.preset_id ? `<span class="pill">${escapeHtml(tr.preset_id)}</span>` : ""}
      ${tr.frozen ? `<span class="pill frozen">Frozen</span>` : ""}
      ${tr.muted ? `<span class="pill">Muted</span>` : ""}`;
    row.appendChild(meta);

    const actions = document.createElement("div");
    actions.className = "row";

    const muteBtn = document.createElement("button");
    muteBtn.className = "secondary";
    muteBtn.textContent = tr.muted ? "Unmute" : "Mute";
    muteBtn.addEventListener("click", async () => {
      const res = await bridge.tools.execute("set_track_mix", { trackId: tr.id, muted: !tr.muted });
      if (tr.id === 1) bridge.audio.setMute(!tr.muted);
      renderState(res.detail);
    });
    actions.appendChild(muteBtn);

    const isSurge = tr.plugin_id === SURGE_PLUGIN_ID;
    const frzBtn = document.createElement("button");
    frzBtn.className = "secondary";
    frzBtn.textContent = tr.frozen ? "Unfreeze" : isSurge ? "Open in Surge" : "Freeze";
    frzBtn.dataset.freezeTrackId = String(tr.id);
    frzBtn.addEventListener("click", async () => {
      // A web instrument renders in the browser: open it in the Surge card, whose Freeze uploads the stem.
      if (isSurge && !tr.frozen) return surgeAction(() => openSurgeTrack(tr))();
      const method = tr.frozen ? "unfreeze_track" : "freeze_track";
      const res = await bridge.tools.execute(method, { trackId: tr.id }, { mirror: !isSurge });
      renderState(res.detail);
      await refreshRevisions();
      appendLog(`${tr.frozen ? "Unfroze" : "Froze"} track ${tr.id}`);
    });
    actions.appendChild(frzBtn);

    row.appendChild(actions);
    trackList.appendChild(row);
  }

  renderSynthPreviewWaveform(detail.mixer_graph.tracks[0]?.tone_hz || 220);
}

async function refreshRevisions() {
  if (!currentDetail) return;
  const res = await bridge.projects.revisions(currentDetail.meta.id);
  revisionList.innerHTML = "";
  for (const rev of (res.revisions || []).slice(0, 6)) {
    const row = document.createElement("div");
    row.className = "rev-row";
    row.innerHTML = `<span><strong>Gen ${rev.generation}</strong> · ${rev.summary}</span>`;
    const btn = document.createElement("button");
    btn.className = "secondary";
    btn.textContent = "Restore";
    btn.addEventListener("click", async () => {
      const out = await bridge.projects.restore(currentDetail.meta.id, rev.generation);
      renderState(out.detail);
      await refreshRevisions();
      appendLog(`Restored generation ${rev.generation} -> Gen ${out.generation}`);
    });
    row.appendChild(btn);
    revisionList.appendChild(row);
  }
}

async function refreshProjects(selectId = null) {
  projectSelect.innerHTML = "";
  const me = await bridge.auth.me();

  const listRes = await bridge.projects.list();
  let projects = listRes.projects || [];
  if (projects.length === 0) {
    const created = await bridge.projects.create("Demo Studio Project");
    projects = [created.meta];
    renderState(created);
  }
  projectSelect.innerHTML = "";
  for (const p of projects) {
    const opt = document.createElement("option");
    opt.value = p.id;
    opt.textContent = `${p.title} (Gen ${p.current_generation})`;
    projectSelect.appendChild(opt);
  }
  const targetId = selectId && projects.some((p) => p.id === selectId) ? selectId : projects[0].id;
  projectSelect.value = targetId;
  const detail = await bridge.projects.open(targetId);
  renderState(detail);
  await refreshRevisions();
  authBadge.textContent = `User: ${me.user.id}`;
  personaSelect.value = me.user.id;
}

personaSelect.addEventListener("change", async () => {
  await bridge.auth.switchPersona(personaSelect.value);
  await refreshProjects();
  appendLog(`Switched user persona to ${personaSelect.value}`);
});

projectSelect.addEventListener("change", async () => {
  const detail = await bridge.projects.open(projectSelect.value);
  renderState(detail);
  await refreshRevisions();
});

createProjectBtn.addEventListener("click", async () => {
  const title = newProjectTitle.value.trim() || "Untitled Studio Project";
  const created = await bridge.projects.create(title);
  await refreshProjects(created.meta.id);
  appendLog(`Created project '${title}' (${created.meta.id})`);
});

saveProjectBtn.addEventListener("click", async () => {
  if (!currentDetail) return;
  const payload = {
    expected_generation: currentDetail.meta.current_generation,
    project: currentDetail.project,
    scenes: currentDetail.scenes,
    arrangement: currentDetail.arrangement,
    mixer_graph: currentDetail.mixer_graph,
    summary: "Manual Studio Save",
  };
  await bridge.opfs.writeDraft("session.json", JSON.stringify(payload));
  const res = await bridge.projects.commit(currentDetail.meta.id, payload);
  renderState(res.detail);
  await refreshRevisions();
  await refreshProjects(currentDetail.meta.id);
  appendLog(`Committed Gen ${res.generation} + staged OPFS draft`);
});

exportWavBtn.addEventListener("click", async () => {
  if (!currentDetail) return;
  const exp = await bridge.projects.exportAudio(currentDetail.meta.id, "wav");
  window.__lastExport = exp;
  const peaks = await bridge.blobs.peaks(exp.sha256);
  drawWaveform(peaks);
  appendLog(`Exported WAV (${exp.byte_size} B, sha=${exp.sha256.slice(0, 12)}...)`);
});

playBtn.addEventListener("click", async () => {
  const hz = currentDetail?.mixer_graph?.tracks?.[0]?.tone_hz || 220;
  await bridge.audio.play(hz);
  transportReadout.textContent = formatTransport({
    playing: true,
    bar: 1,
    beat: 1,
    bpm: Number(bpmInput.value) || 120,
  });
});

stopBtn.addEventListener("click", () => {
  bridge.audio.stop();
  transportReadout.textContent = formatTransport({
    playing: false,
    bar: 1,
    beat: 1,
    bpm: Number(bpmInput.value) || 120,
  });
});

eqSlider.addEventListener("input", () => {
  const v = Number(eqSlider.value);
  eqVal.textContent = `${v} Hz`;
  bridge.audio.setEq(v);
});

delaySlider.addEventListener("input", () => {
  const v = Number(delaySlider.value);
  delayVal.textContent = v.toFixed(2);
  bridge.audio.setDelayMix(v);
});

genTrackBtn.addEventListener("click", async () => {
  const name = trackNameInput.value.trim() || "Synth Track";
  const toneHz = Number(trackHzInput.value) || 330;
  const res = await bridge.tools.execute("generate_track", {
    name,
    toneHz,
    pluginId: pluginSelect.value,
  });
  renderState(res.detail);
  await refreshRevisions();
  appendLog(`Generated track '${name}'`);
});

createSceneBtn.addEventListener("click", async () => {
  const name = sceneNameInput.value.trim() || "Scene";
  const tracks = (currentDetail?.mixer_graph?.tracks || []).map((t) => t.id);
  const res = await bridge.tools.execute("create_scene", { name, tracks });
  renderState(res.detail);
  await refreshRevisions();
  appendLog(`Created scene '${name}'`);
});

choosePluginBtn.addEventListener("click", async () => {
  try {
    const res = await bridge.tools.execute("choose_plugin", {
      trackId: 1,
      pluginId: pluginSelect.value,
    });
    renderState(res.detail);
    await refreshRevisions();
    appendLog(`Chose plugin '${res.result.pluginId}' on Track 1`);
  } catch (err) {
    appendLog(`Plugin refused: ${err.message}`);
  }
});

loadPluginWasmBtn.addEventListener("click", async () => {
  await bridge.audio.loadDynamicPlugin(0.5);
});

setupTimelineBtn.addEventListener("click", async () => {
  await bridge.audio.setupTimeline(2, Number(bpmInput.value) || 120);
  appendLog("Configured 2-bar Procession timeline");
});

midiBtn.addEventListener("click", async () => {
  if (!navigator.requestMIDIAccess) {
    appendLog("WebMIDI unavailable in this browser");
    return;
  }
  await bridge.audio.ensureWorklet();
  const access = await navigator.requestMIDIAccess();
  for (const input of access.inputs.values()) {
    input.onmidimessage = (m) => {
      const [status, key, vel] = m.data;
      const cmd = status & 0xf0;
      if (cmd === 0x90 && vel > 0) bridge.audio.noteOn(key, vel);
      else if (cmd === 0x80 || (cmd === 0x90 && vel === 0)) bridge.audio.noteOff(key);
    };
  }
  appendLog(`WebMIDI connected (${access.inputs.size} inputs)`);
});

c4Btn.addEventListener("mousedown", () => bridge.audio.noteOn(60, 100));
c4Btn.addEventListener("mouseup", () => bridge.audio.noteOff(60));
recArmBtn.addEventListener("click", () => bridge.audio.armMic().catch((e) => appendLog(e.message)));
recCommitBtn.addEventListener("click", () => bridge.audio.commitTake("Mic Take"));

audioUploadInput.addEventListener("change", async () => {
  const file = audioUploadInput.files?.[0];
  if (!file || !currentDetail) return;
  const buf = await file.arrayBuffer();
  const digest = await crypto.subtle.digest("SHA-256", buf);
  const sha = Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
  const ext = file.name.toLowerCase().endsWith(".qoa") ? "qoa" : "wav";
  await bridge.blobs.upload(sha, ext, "stem", buf);
  const res = await bridge.tools.execute("attach_blob_clip", { trackId: 1, sha256: sha });
  renderState(res.detail);
  const peaks = await bridge.blobs.peaks(sha);
  drawWaveform(peaks);
  appendLog(`Uploaded ${file.name} (${sha.slice(0, 12)}...)`);
});

// ---- Surge XT: a web instrument track ------------------------------------------------------------------------
//
// The server records the track, its plugin and preset; the page renders the instrument, each preset on its own
// Worker (instrument-host.js) so a change never stalls audio. A freeze renders offline on another Worker, is
// encoded as WAV and uploaded to the blob store, and the track is frozen with that blob (`blobSha256`), so the
// stem lives with the project. The instrument (GPL-3.0-or-later, signalsandsorcery/surge-wasm-headless) is
// fetched at runtime from the URLs in the server's plugin catalog; this page never bundles it.

const surgeTrackBtn = document.getElementById("surgeTrackBtn");
const surgeRole = document.getElementById("surgeRole");
const surgePreset = document.getElementById("surgePreset");
const surgeShuffleBtn = document.getElementById("surgeShuffleBtn");
const surgeHoldBtn = document.getElementById("surgeHoldBtn");
const surgeFreezeBtn = document.getElementById("surgeFreezeBtn");
const surgeUnfreezeBtn = document.getElementById("surgeUnfreezeBtn");
const surgeStatus = document.getElementById("surgeStatus");

const surge = { trackId: 0, host: null, lib: null, presetId: null, generation: 0, presetBytes: null, assets: [] };

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function setSurgeStatus(text) {
  surgeStatus.textContent = text;
  appendLog("Surge: " + text);
}

const surgeAction = (fn) => async () => {
  try {
    await fn();
  } catch (err) {
    setSurgeStatus("error: " + (err.message || err));
  }
};

function fillPresetSelect() {
  const role = surgeRole.value || undefined;
  surgePreset.replaceChildren(
    ...surge.lib.list({ role }).map((p) => new Option(`${p.name} (${p.category})`, p.id, false, p.id === surge.presetId)),
  );
}

/** Loads the instrument (once): the catalog entry, the ring module, the compiled wasm and the preset library. */
async function ensureSurgeHost() {
  const node = await bridge.audio.ensureWorklet();
  const ctx = bridge.audio.context();
  if (!self.crossOriginIsolated) throw new Error("Surge tracks need a cross-origin-isolated page (COOP/COEP)");
  if (surge.host) return;
  const info = (await bridge.plugins.list()).find((p) => p.id === SURGE_PLUGIN_ID);
  if (!info) throw new Error(`the server's catalog has no ${SURGE_PLUGIN_ID}`);
  const ringUrl = new URL("/lib/render-ring.js", location.href).href;
  await ctx.audioWorklet.addModule(ringUrl);
  const [ring, wasmModule] = await Promise.all([import(ringUrl), WebAssembly.compileStreaming(fetch(info.url))]);
  surge.lib = new PresetLibrary({ manifestUrl: info.presetManifestUrl, cache: new IdbPresetCache() });
  await surge.lib.load();
  surgeRole.replaceChildren(new Option("any role", ""), ...surge.lib.roles().map(([r, n]) => new Option(`${r} (${n})`, r)));
  surge.host = new WorkerInstrumentHost({
    ring,
    ringUrl,
    port: node.port,
    workerUrl: new URL("/instrument-worker.js", location.href).href,
    slotUrl: new URL("/instrument-slot.js", location.href).href,
    registerUrl: new URL(info.registerUrl, location.href).href,
    id: info.instrumentId,
    wasmModule,
    sampleRate: ctx.sampleRate,
    onFault: (m) => setSurgeStatus("instrument fault: " + m),
  });
}

/** createTrack({ loadSynth: true }): a new server track playing Surge XT, with a first preset loaded. */
async function createSurgeTrack() {
  await ensureSurgeHost();
  const res = await bridge.tools.execute("generate_track", { name: "Surge XT", pluginId: SURGE_PLUGIN_ID });
  renderState(res.detail);
  await refreshRevisions();
  const first = surge.lib.shuffle({ role: surgeRole.value || "pad" }) || surge.lib.list()[0];
  await openSurgeTrack({ id: res.result.trackId, preset_id: first.id });
}

/** Plays an existing Surge track in the card, with its saved preset (or a shuffled pad). */
async function openSurgeTrack(tr) {
  await ensureSurgeHost();
  surge.trackId = tr.id;
  surge.presetId = null;
  fillPresetSelect();
  const presetId = tr.preset_id && surge.lib.list().some((p) => p.id === tr.preset_id)
    ? tr.preset_id
    : (surge.lib.shuffle({ role: "pad" }) || surge.lib.list()[0]).id;
  setSurgeStatus(`track ${tr.id} open`);
  await choosePreset(presetId);
}

/** Records the choice on the server, fetches the preset (cache first) and crossfades to it on a new Worker. */
async function choosePreset(presetId) {
  if (!surge.host || !surge.trackId) return;
  const generation = ++surge.generation;
  const t0 = performance.now();
  const [res, fetched] = await Promise.all([
    bridge.tools.execute("choose_preset", { trackId: surge.trackId, presetId }),
    surge.lib.fetchPreset(presetId),
  ]);
  if (generation !== surge.generation) return; // a later choice won
  const ready = await surge.host.loadPreset(fetched.preset, { assets: fetched.assets });
  if (ready.superseded || generation !== surge.generation) return;
  surge.presetId = presetId;
  surge.presetBytes = fetched.preset;
  surge.assets = fetched.assets;
  surgePreset.value = presetId;
  renderState(res.detail);
  const ms = (performance.now() - t0).toFixed(0);
  setSurgeStatus(`${fetched.entry.name} (${fetched.entry.category}) on track ${surge.trackId}: loaded in ${ms} ms`);
}

/** 16-bit PCM stereo WAV. */
function encodeWav16(left, right, sampleRate) {
  const frames = left.length;
  const buf = new ArrayBuffer(44 + frames * 4);
  const v = new DataView(buf);
  const str = (o, s) => [...s].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF");
  v.setUint32(4, 36 + frames * 4, true);
  str(8, "WAVE");
  str(12, "fmt ");
  v.setUint32(16, 16, true);
  v.setUint16(20, 1, true);
  v.setUint16(22, 2, true);
  v.setUint32(24, sampleRate, true);
  v.setUint32(28, sampleRate * 4, true);
  v.setUint16(32, 4, true);
  v.setUint16(34, 16, true);
  str(36, "data");
  v.setUint32(40, frames * 4, true);
  const q = (x) => Math.round(Math.max(-1, Math.min(1, x)) * 32767);
  for (let i = 0, o = 44; i < frames; i++, o += 4) {
    v.setInt16(o, q(left[i]), true);
    v.setInt16(o + 2, q(right[i]), true);
  }
  return buf;
}

async function sha256Hex(buf) {
  const digest = await crypto.subtle.digest("SHA-256", buf);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** ❄ Freeze: renders a 2-bar phrase offline, uploads it as the track's stem and freezes the track with it. */
async function freezeSurgeTrack() {
  if (!surge.host || !surge.presetBytes) throw new Error("open a Surge track first");
  const rate = bridge.audio.context().sampleRate;
  const beat = rate / 2; // 120 BPM
  const events = [];
  [60, 64, 67, 72, 67, 64, 60, 55].forEach((key, i) => {
    events.push([Math.round(i * beat), 0x90, key, 100], [Math.round((i + 0.9) * beat), 0x80, key, 0]);
  });
  setSurgeStatus("freezing…");
  const { left, right, renderMs } = await surge.host.freeze(surge.presetBytes, 4, events, { assets: surge.assets });
  const wav = encodeWav16(left, right, rate);
  const sha = await sha256Hex(wav);
  await bridge.blobs.upload(sha, "wav", "stem", wav);
  const res = await bridge.tools.execute("freeze_track", { trackId: surge.trackId, blobSha256: sha }, { mirror: false });
  surge.host.stop();
  renderState(res.detail);
  await refreshRevisions();
  drawWaveform(await bridge.blobs.peaks(sha));
  window.__lastSurgeFreeze = { trackId: surge.trackId, sha256: sha, bytes: wav.byteLength, renderMs };
  setSurgeStatus(`❄ frozen: ${left.length} frames in ${renderMs.toFixed(0)} ms, stem ${sha.slice(0, 12)}… uploaded`);
}

async function unfreezeSurgeTrack() {
  if (!surge.trackId) return;
  const res = await bridge.tools.execute("unfreeze_track", { trackId: surge.trackId }, { mirror: false });
  renderState(res.detail);
  await refreshRevisions();
  if (surge.presetId) await choosePreset(surge.presetId);
}

surgeTrackBtn.addEventListener("click", surgeAction(createSurgeTrack));
surgePreset.addEventListener("change", surgeAction(() => choosePreset(surgePreset.value)));
surgeRole.addEventListener("change", () => surge.lib && fillPresetSelect());
surgeShuffleBtn.addEventListener(
  "click",
  surgeAction(async () => {
    const pick = surge.lib && surge.lib.shuffle({ role: surgeRole.value || undefined, exclude: surge.presetId });
    if (pick) await choosePreset(pick.id);
  }),
);
surgeFreezeBtn.addEventListener("click", surgeAction(freezeSurgeTrack));
surgeUnfreezeBtn.addEventListener("click", surgeAction(unfreezeSurgeTrack));
surgeHoldBtn.addEventListener("mousedown", () => surge.host && surge.host.noteOn(60, 100));
surgeHoldBtn.addEventListener("mouseup", () => surge.host && surge.host.noteOff(60));
surgeHoldBtn.addEventListener("mouseleave", () => surge.host && surge.host.noteOff(60));

refreshProjects().catch((err) => appendLog(`Init error: ${err.message}`));
