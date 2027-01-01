import {
  downsamplePeaks,
  formatTransport,
  linearToDbfs,
  meterFillRatio,
  triggerPadStatus,
} from "/glyphwork.js";
import { createWebSaasBridge } from "/studio-bridge.js";
import {
  DEFAULT_WEB_INSTRUMENT_ID,
  WorkerInstrumentHost,
  parseSourceInfo,
  webInstrumentsFromCatalog,
} from "/instrument-host.js";
import { IdbPresetCache, PresetLibrary } from "/instrument-presets.js";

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
    if (msg.type === "instrumentRingRetired") {
      for (const host of retiredHosts) {
        host.handleMessage(msg);
        if (host.live.size === 0) retiredHosts.delete(host);
      }
      if (instrumentState.host) instrumentState.host.handleMessage(msg);
    } else if (msg.type === "instrumentFault") {
      setInstrumentStatus("instrument fault: " + msg.message);
    }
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
    meta.innerHTML = `<strong>${escapeHtml(tr.name)}</strong>
      <span class="pill">#${tr.id} · ${Math.round(tr.tone_hz)} Hz</span>
      <span class="pill">${escapeHtml(tr.plugin_id)}</span>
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

    const webEntry = webInstrumentCatalog.get(tr.plugin_id);
    const isWebInst = Boolean(webEntry) || tr.plugin_id === DEFAULT_WEB_INSTRUMENT_ID;
    const instLabel = webEntry ? webEntry.label : "Surge XT";
    const frzBtn = document.createElement("button");
    frzBtn.className = "secondary";
    frzBtn.textContent = tr.frozen ? "Unfreeze" : isWebInst ? `Open in ${instLabel}` : "Freeze";
    frzBtn.dataset.freezeTrackId = String(tr.id);
    frzBtn.addEventListener("click", async () => {
      // A web instrument renders in the browser: open it in the Web Instrument card, whose Freeze uploads the stem.
      if (isWebInst && !tr.frozen) return instrumentAction(() => openInstrumentTrack(tr))();
      const method = tr.frozen ? "unfreeze_track" : "freeze_track";
      const res = await bridge.tools.execute(method, { trackId: tr.id }, { mirror: !isWebInst });
      renderState(res.detail);
      await refreshRevisions();
      if (isWebInst && tr.frozen && instrumentState.trackId === tr.id && instrumentState.presetId) {
        await choosePreset(instrumentState.presetId);
      }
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
    const created = await bridge.projects.create("Demo Lab Project");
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
  // The server may have been started with a persona of its own (GRIMOIRE_DEV_USER_ID).
  if (!Array.from(personaSelect.options).some((o) => o.value === me.user.id)) {
    personaSelect.add(new Option(me.user.id, me.user.id));
  }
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
  const title = newProjectTitle.value.trim() || "Untitled Lab Project";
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
    summary: "Manual Lab Save",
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

// ---- Web Instruments: runtime-loaded WebAssembly synths & presets --------------------------------------------
//
// The server records the track, its plugin and preset; the page renders the chosen web instrument, each preset on
// its own Worker (instrument-host.js) so a change never stalls audio. A freeze renders offline on another Worker,
// is encoded as WAV and uploaded to the blob store, and the track is frozen with that blob (`blobSha256`), so the
// stem lives with the project. Instruments are fetched at runtime from the URLs in the server's plugin catalog
// (`bridge.plugins.list()`) and report their exact Corresponding Source via `wasm_synth_source_info()`.

const instrumentCardTitle = document.getElementById("instrumentCardTitle");
const instrumentLicenseBadge = document.getElementById("instrumentLicenseBadge");
const instrumentSelect = document.getElementById("instrumentSelect");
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

const instrumentNoticeLicense = document.getElementById("instrumentNoticeLicense");
const instrumentSourceLink = document.getElementById("instrumentSourceLink");
const instrumentSourceInfoText = document.getElementById("instrumentSourceInfoText");
const instrumentWarrantyText = document.getElementById("instrumentWarrantyText");
const footerLicenseBadge = document.getElementById("footerLicenseBadge");
const footerInstrumentName = document.getElementById("footerInstrumentName");
const footerSourceLink = document.getElementById("footerSourceLink");
const footerSourceInfoText = document.getElementById("footerSourceInfoText");

const webInstrumentCatalog = new Map(); // pluginId -> normalized catalog entry
const compiledBundles = new Map(); // pluginId -> Promise<{ entry, wasmModule, lib }>
const presetLibraries = new Map(); // manifestUrl -> Promise<PresetLibrary>
const liveSourceByPlugin = new Map(); // pluginId -> latest wasm_synth_source_info() string
const retiredHosts = new Set(); // outgoing hosts awaiting instrumentRingRetired
const sharedPresetCache = new IdbPresetCache();
let ringBundlePromise = null;

const instrumentState = {
  pluginId: DEFAULT_WEB_INSTRUMENT_ID,
  entry: null,
  trackId: 0,
  host: null,
  lib: null,
  presetId: null,
  generation: 0,
  presetBytes: null,
  assets: [],
};

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function currentInstrumentLabel() {
  return (instrumentState.entry && instrumentState.entry.label) || "Instrument";
}

function setInstrumentStatus(text) {
  surgeStatus.textContent = text;
  appendLog(`${currentInstrumentLabel()}: ${text}`);
}

const instrumentAction = (fn) => async () => {
  try {
    await fn();
  } catch (err) {
    setInstrumentStatus("error: " + (err.message || err));
  }
};

function updateInstrumentChrome(entry) {
  const label = (entry && entry.label) || "Surge XT";
  instrumentCardTitle.textContent = `Web Instrument · ${label} (loaded at runtime)`;
  surgeTrackBtn.textContent = `New ${label} Track`;
  updateLegalDisclosure(entry, entry ? liveSourceByPlugin.get(entry.id) || null : null);
}

function updateLegalDisclosure(entry, liveSourceInfo) {
  const parsed = parseSourceInfo(liveSourceInfo, {
    license: entry && entry.license,
    sourceUrl: entry && entry.sourceUrl,
  });
  const licenseLabel = parsed.license || "Open Source";
  const label = (entry && entry.label) || "Surge XT";
  const readout =
    parsed.raw || "Not yet instantiated — load a track or preset to query wasm_synth_source_info()";
  const href = parsed.sourceUrl || "https://signalsandsorcery.com/open-source-notices/";
  const linkText = parsed.commit
    ? `Corresponding Source (${parsed.commit.slice(0, 12)})`
    : "Corresponding Source";

  instrumentLicenseBadge.textContent = licenseLabel;
  instrumentNoticeLicense.textContent = licenseLabel;
  footerLicenseBadge.textContent = licenseLabel;
  footerInstrumentName.textContent = label;
  instrumentSourceInfoText.textContent = readout;
  footerSourceInfoText.textContent = readout;
  instrumentSourceLink.href = href;
  instrumentSourceLink.textContent = linkText;
  footerSourceLink.href = href;
  footerSourceLink.textContent = linkText;
  instrumentWarrantyText.textContent = parsed.noWarranty;
}

function fillRoleSelect(preferredRole) {
  if (!instrumentState.lib) {
    surgeRole.replaceChildren(new Option("any role", ""));
    return;
  }
  const roles = instrumentState.lib.roles();
  surgeRole.replaceChildren(
    new Option("any role", ""),
    ...roles.map(([r, n]) => new Option(`${r} (${n})`, r)),
  );
  if (preferredRole && roles.some(([r]) => r === preferredRole)) {
    surgeRole.value = preferredRole;
  } else {
    surgeRole.value = "";
  }
}

function fillCategorySelect(preferredCategory) {
  if (!instrumentState.lib) {
    surgeCategory.replaceChildren(new Option("any category", ""));
    return;
  }
  const role = surgeRole.value || undefined;
  const cats = instrumentState.lib.categories({ role });
  const keep = preferredCategory !== undefined ? preferredCategory : surgeCategory.value;
  surgeCategory.replaceChildren(
    new Option("any category", ""),
    ...cats.map(([c, n]) => new Option(`${c} (${n})`, c)),
  );
  if (keep && cats.some(([c]) => c === keep)) {
    surgeCategory.value = keep;
  } else {
    surgeCategory.value = "";
  }
}

function fillPresetSelect() {
  if (!instrumentState.lib) {
    surgePreset.replaceChildren();
    return;
  }
  const matches = instrumentState.lib.list({
    role: surgeRole.value || undefined,
    category: surgeCategory.value || undefined,
    query: surgeSearch.value || undefined,
  });
  if (matches.length === 0) {
    const empty = new Option("no matching presets", "");
    empty.disabled = true;
    surgePreset.replaceChildren(empty);
    return;
  }
  surgePreset.replaceChildren(
    ...matches.map((p) => new Option(`${p.name} (${p.category})`, p.id, false, p.id === instrumentState.presetId)),
  );
}

async function loadPresetLibrary(manifestUrl) {
  if (!manifestUrl) return null;
  if (!presetLibraries.has(manifestUrl)) {
    const promise = (async () => {
      const lib = new PresetLibrary({ manifestUrl, cache: sharedPresetCache });
      await lib.load();
      return lib;
    })().catch((err) => {
      presetLibraries.delete(manifestUrl);
      throw err;
    });
    presetLibraries.set(manifestUrl, promise);
  }
  return presetLibraries.get(manifestUrl);
}

async function ensureRingBundle(ctx) {
  if (!ringBundlePromise) {
    const ringUrl = new URL("/lib/render-ring.js", location.href).href;
    ringBundlePromise = Promise.all([ctx.audioWorklet.addModule(ringUrl), import(ringUrl)])
      .then(([, ring]) => ({ ring, ringUrl }))
      .catch((err) => {
        ringBundlePromise = null;
        throw err;
      });
  }
  return ringBundlePromise;
}

async function initInstrumentCatalog() {
  const catalog = await bridge.plugins.list();
  const { instruments, defaultId } = webInstrumentsFromCatalog(catalog, DEFAULT_WEB_INSTRUMENT_ID);
  webInstrumentCatalog.clear();
  for (const entry of instruments) {
    webInstrumentCatalog.set(entry.id, entry);
    const existsInChooser = Array.from(pluginSelect.options).some((opt) => opt.value === entry.id);
    if (!existsInChooser) {
      pluginSelect.appendChild(new Option(`${entry.id} (${entry.label})`, entry.id));
    }
  }
  if (instruments.length > 0) {
    instrumentSelect.replaceChildren(
      ...instruments.map((entry) =>
        new Option(
          entry.license ? `${entry.label} (${entry.license})` : entry.label,
          entry.id,
          false,
          entry.id === defaultId,
        ),
      ),
    );
    const selected = webInstrumentCatalog.get(defaultId) || instruments[0];
    instrumentState.pluginId = selected.id;
    instrumentState.entry = selected;
    instrumentSelect.value = selected.id;
    updateInstrumentChrome(selected);
  }
}

async function resolveCatalogEntry(pluginId) {
  if (!webInstrumentCatalog.has(pluginId)) {
    await initInstrumentCatalog();
  }
  const entry = webInstrumentCatalog.get(pluginId);
  if (!entry) throw new Error(`the server's catalog has no web instrument '${pluginId}'`);
  return entry;
}

/** Loads and compiles the selected web instrument (`pluginId`), switching hosts cleanly if changed. */
async function ensureInstrumentHost(pluginId = instrumentSelect.value || DEFAULT_WEB_INSTRUMENT_ID, preferredRole) {
  const node = await bridge.audio.ensureWorklet();
  const ctx = bridge.audio.context();
  if (!self.crossOriginIsolated) {
    throw new Error("Web instrument tracks need a cross-origin-isolated page (COOP/COEP)");
  }
  const entry = await resolveCatalogEntry(pluginId);
  if (instrumentState.host && instrumentState.pluginId === entry.id) {
    return entry;
  }

  const { ring, ringUrl } = await ensureRingBundle(ctx);
  if (!compiledBundles.has(entry.id)) {
    const bundlePromise = Promise.all([
      WebAssembly.compileStreaming(fetch(entry.moduleUrl)),
      loadPresetLibrary(entry.presetManifestUrl),
    ])
      .then(([wasmModule, lib]) => ({ entry, wasmModule, lib }))
      .catch((err) => {
        compiledBundles.delete(entry.id);
        throw err;
      });
    compiledBundles.set(entry.id, bundlePromise);
  }
  const { wasmModule, lib } = await compiledBundles.get(entry.id);

  if (instrumentState.host) {
    const prev = instrumentState.host;
    retiredHosts.add(prev);
    prev.stop();
    prev.dispose();
  }

  const keepRole = preferredRole !== undefined ? preferredRole : surgeRole.value || undefined;
  instrumentState.pluginId = entry.id;
  instrumentState.entry = entry;
  instrumentState.lib = lib;
  instrumentState.presetId = null;
  instrumentState.presetBytes = null;
  instrumentState.assets = [];
  instrumentSelect.value = entry.id;
  updateInstrumentChrome(entry);

  fillRoleSelect(keepRole);
  fillCategorySelect("");
  fillPresetSelect();

  instrumentState.host = new WorkerInstrumentHost({
    ring,
    ringUrl,
    port: node.port,
    workerUrl: new URL("/instrument-worker.js", location.href).href,
    slotUrl: new URL("/instrument-slot.js", location.href).href,
    registerUrl: new URL(entry.registerUrl, location.href).href,
    id: entry.instrumentId,
    wasmModule,
    sampleRate: ctx.sampleRate,
    onFault: (m) => setInstrumentStatus("instrument fault: " + m),
    onSourceInfo: (sourceInfo) => {
      if (sourceInfo) liveSourceByPlugin.set(entry.id, sourceInfo);
      if (instrumentState.pluginId === entry.id) {
        updateLegalDisclosure(entry, sourceInfo);
      }
    },
  });
  return entry;
}

/** Creates a new server track playing the selected web instrument, with a role-matched default preset loaded. */
async function createInstrumentTrack() {
  const pluginId = instrumentSelect.value || DEFAULT_WEB_INSTRUMENT_ID;
  const entry = await ensureInstrumentHost(pluginId);
  const res = await bridge.tools.execute("generate_track", {
    name: entry.label,
    pluginId: entry.id,
  });
  renderState(res.detail);
  await refreshRevisions();
  const first =
    instrumentState.lib &&
    instrumentState.lib.pickDefault({
      role: surgeRole.value || "pad",
      category: surgeCategory.value || undefined,
      query: surgeSearch.value || undefined,
    });
  await openInstrumentTrack({
    id: res.result.trackId,
    plugin_id: res.result.pluginId || entry.id,
    preset_id: first ? first.id : null,
  });
}

/** Opens an existing web-instrument track in the card, loading its saved preset or a role-matched default. */
async function openInstrumentTrack(tr) {
  const pluginId = tr.plugin_id || instrumentSelect.value || DEFAULT_WEB_INSTRUMENT_ID;
  await ensureInstrumentHost(pluginId);
  instrumentState.trackId = tr.id;
  instrumentState.presetId = null;
  fillPresetSelect();
  setInstrumentStatus(`track ${tr.id} open (${currentInstrumentLabel()})`);
  if (!instrumentState.lib) return;
  const savedExists = Boolean(tr.preset_id && instrumentState.lib.get(tr.preset_id));
  const fallback = instrumentState.lib.pickDefault({
    role: surgeRole.value || "pad",
    category: surgeCategory.value || undefined,
    query: surgeSearch.value || undefined,
  });
  const presetId = savedExists ? tr.preset_id : fallback && fallback.id;
  if (presetId) await choosePreset(presetId);
}

/** Switches the active instrument from `#instrumentSelect`, updating any open track and picking a role-matched preset. */
async function switchSelectedInstrument() {
  const nextPluginId = instrumentSelect.value || DEFAULT_WEB_INSTRUMENT_ID;
  const desiredRole = surgeRole.value || undefined;
  const entry = await resolveCatalogEntry(nextPluginId);
  updateInstrumentChrome(entry);

  if (!instrumentState.trackId) {
    instrumentState.pluginId = entry.id;
    instrumentState.entry = entry;
    if (entry.presetManifestUrl) {
      instrumentState.lib = await loadPresetLibrary(entry.presetManifestUrl);
      fillRoleSelect(desiredRole);
      fillCategorySelect("");
      fillPresetSelect();
    }
    return;
  }

  const chosen = await bridge.tools.execute(
    "choose_plugin",
    { trackId: instrumentState.trackId, pluginId: entry.id },
    { mirror: false },
  );
  renderState(chosen.detail);
  await refreshRevisions();

  await ensureInstrumentHost(entry.id, desiredRole);
  if (instrumentState.lib) {
    const pick = instrumentState.lib.pickDefault({
      role: surgeRole.value || desiredRole || "pad",
      category: surgeCategory.value || undefined,
      query: surgeSearch.value || undefined,
    });
    if (pick) await choosePreset(pick.id);
  }
}

/** Records the choice on the server, fetches the preset (cache first) and crossfades to it on a new Worker. */
async function choosePreset(presetId) {
  if (!presetId || !instrumentState.host || !instrumentState.lib || !instrumentState.trackId) return;
  const generation = ++instrumentState.generation;
  const t0 = performance.now();
  const [res, fetched] = await Promise.all([
    bridge.tools.execute("choose_preset", { trackId: instrumentState.trackId, presetId }),
    instrumentState.lib.fetchPreset(presetId),
  ]);
  if (generation !== instrumentState.generation) return; // a later choice won
  const ready = await instrumentState.host.loadPreset(fetched.preset, { assets: fetched.assets });
  if (ready.superseded || generation !== instrumentState.generation) return;
  instrumentState.presetId = presetId;
  instrumentState.presetBytes = fetched.preset;
  instrumentState.assets = fetched.assets;
  fillPresetSelect();
  surgePreset.value = presetId;
  renderState(res.detail);
  const ms = (performance.now() - t0).toFixed(0);
  setInstrumentStatus(
    `${fetched.entry.name} (${fetched.entry.category}) on track ${instrumentState.trackId}: loaded in ${ms} ms`,
  );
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
async function freezeInstrumentTrack() {
  if (!instrumentState.host || !instrumentState.presetBytes) {
    throw new Error("open a web instrument track first");
  }
  const rate = bridge.audio.context().sampleRate;
  const beat = rate / 2; // 120 BPM
  const events = [];
  [60, 64, 67, 72, 67, 64, 60, 55].forEach((key, i) => {
    events.push([Math.round(i * beat), 0x90, key, 100], [Math.round((i + 0.9) * beat), 0x80, key, 0]);
  });
  setInstrumentStatus("freezing…");
  const { left, right, renderMs } = await instrumentState.host.freeze(instrumentState.presetBytes, 4, events, {
    assets: instrumentState.assets,
  });
  const wav = encodeWav16(left, right, rate);
  const sha = await sha256Hex(wav);
  await bridge.blobs.upload(sha, "wav", "stem", wav);
  const res = await bridge.tools.execute(
    "freeze_track",
    { trackId: instrumentState.trackId, blobSha256: sha },
    { mirror: false },
  );
  instrumentState.host.stop();
  renderState(res.detail);
  await refreshRevisions();
  drawWaveform(await bridge.blobs.peaks(sha));
  const freezeReport = {
    trackId: instrumentState.trackId,
    pluginId: instrumentState.pluginId,
    sha256: sha,
    bytes: wav.byteLength,
    renderMs,
  };
  window.__lastSurgeFreeze = freezeReport;
  window.__lastInstrumentFreeze = freezeReport;
  setInstrumentStatus(
    `❄ frozen: ${left.length} frames in ${renderMs.toFixed(0)} ms, stem ${sha.slice(0, 12)}… uploaded`,
  );
}

async function unfreezeInstrumentTrack() {
  if (!instrumentState.trackId) return;
  const res = await bridge.tools.execute(
    "unfreeze_track",
    { trackId: instrumentState.trackId },
    { mirror: false },
  );
  renderState(res.detail);
  await refreshRevisions();
  if (instrumentState.presetId) await choosePreset(instrumentState.presetId);
}

instrumentSelect.addEventListener("change", instrumentAction(switchSelectedInstrument));
surgeTrackBtn.addEventListener("click", instrumentAction(createInstrumentTrack));
surgePreset.addEventListener("change", instrumentAction(() => choosePreset(surgePreset.value)));
surgeRole.addEventListener("change", () => {
  if (!instrumentState.lib) return;
  fillCategorySelect();
  fillPresetSelect();
});
surgeCategory.addEventListener("change", () => instrumentState.lib && fillPresetSelect());
surgeSearch.addEventListener("input", () => instrumentState.lib && fillPresetSelect());
surgeShuffleBtn.addEventListener(
  "click",
  instrumentAction(async () => {
    const pick =
      instrumentState.lib &&
      instrumentState.lib.shuffle({
        role: surgeRole.value || undefined,
        category: surgeCategory.value || undefined,
        query: surgeSearch.value || undefined,
        exclude: instrumentState.presetId,
      });
    if (pick) await choosePreset(pick.id);
    else setInstrumentStatus("no matching presets to shuffle");
  }),
);
surgeFreezeBtn.addEventListener("click", instrumentAction(freezeInstrumentTrack));
surgeUnfreezeBtn.addEventListener("click", instrumentAction(unfreezeInstrumentTrack));
surgeHoldBtn.addEventListener("mousedown", () => instrumentState.host && instrumentState.host.noteOn(60, 100));
surgeHoldBtn.addEventListener("mouseup", () => instrumentState.host && instrumentState.host.noteOff(60));
surgeHoldBtn.addEventListener("mouseleave", () => instrumentState.host && instrumentState.host.noteOff(60));

(async () => {
  await initInstrumentCatalog().catch((err) => appendLog(`Catalog note: ${err.message}`));
  await refreshProjects();
})().catch((err) => appendLog(`Init error: ${err.message}`));
