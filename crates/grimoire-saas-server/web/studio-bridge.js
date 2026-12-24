// WebSaasBridge: sas-app `window.electronAPI` / `StudioHostBridge` adapter for Studio on Web.
const STORE_PREFIX = "sas-";

async function apiFetch(url, opts = {}) {
  const res = await fetch(url, {
    credentials: "same-origin",
    ...opts,
  });
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) {
    const err = new Error((data && data.message) || `HTTP ${res.status}`);
    err.status = res.status;
    err.data = data;
    throw err;
  }
  return data;
}

export function createWebSaasBridge(hooks = {}) {
  let activeProjectId = null;
  let audioCtx = null;
  let workletNode = null;
  const opfsWorker = typeof Worker !== "undefined" ? new Worker("/opfs-worker.js") : null;
  let opfsSeq = 1;

  function callOpfs(op, filename, payload) {
    if (!opfsWorker) return Promise.reject(new Error("Web Worker unavailable"));
    return new Promise((resolve, reject) => {
      const id = opfsSeq++;
      const handler = (ev) => {
        if (ev.data && ev.data.id === id) {
          opfsWorker.removeEventListener("message", handler);
          ev.data.ok ? resolve(ev.data) : reject(new Error(ev.data.error));
        }
      };
      opfsWorker.addEventListener("message", handler);
      opfsWorker.postMessage({ id, op, filename, payload });
    });
  }

  async function ensureWorklet() {
    if (audioCtx && workletNode) {
      if (audioCtx.state === "suspended") await audioCtx.resume();
      return workletNode;
    }
    audioCtx = new AudioContext({ latencyHint: "interactive" });
    const wasmResp = await fetch("/grimoire_web.wasm", { credentials: "same-origin" });
    if (!wasmResp.ok) throw new Error(`Failed to fetch /grimoire_web.wasm (${wasmResp.status})`);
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
      if (hooks.onWorkletMessage) hooks.onWorkletMessage(msg);
      if (msg.type === "meter" && hooks.onMeter) hooks.onMeter(msg.peak || 0);
      else if (msg.type === "ready" && hooks.onLog) {
        hooks.onLog(`Studio AudioWorklet ready @ ${audioCtx.sampleRate} Hz (COI=${self.crossOriginIsolated})`);
      } else if (msg.type === "pluginLoaded" && hooks.onLog) {
        hooks.onLog(`Dynamic external WASM plugin loaded: ${msg.id} (ABI=${msg.abi})`);
      } else if (msg.type === "rpc" && hooks.onLog) {
        hooks.onLog(`Worklet RPC: ${msg.response}`);
      } else if (msg.type === "error" && hooks.onLog) {
        hooks.onLog(`Worklet error: ${msg.message}`);
      }
    };
    workletNode.connect(audioCtx.destination);
    if (audioCtx.state === "suspended") await audioCtx.resume();
    return workletNode;
  }

  let rpcSeq = 1;
  async function postWorkletRpc(method, params = {}) {
    const node = await ensureWorklet();
    node.port.postMessage({
      type: "rpc",
      json: JSON.stringify({ jsonrpc: "2.0", id: rpcSeq++, method, params }),
    });
  }

  const bridge = {
    capabilities: {
      runtime: "web-saas",
      hasNativeFs: false,
      hasOpfsCache: true,
      authProvider: "local-dev-clerk-compatible",
    },
    setActiveProject(projectId) {
      activeProjectId = projectId;
    },
    getActiveProject() {
      return activeProjectId;
    },
    gateway: {
      async getUser() {
        const res = await apiFetch("/api/v1/auth/me");
        return res.user;
      },
      async getUsage() {
        return { mode: "local-saas", quotaBytes: 512 * 1024 * 1024 };
      },
    },
    plugins: {
      /** The server's plugin catalog (web instruments carry their module, register and preset URLs). */
      async list() {
        return apiFetch("/api/v1/plugins");
      },
    },
    store: {
      async get(key) {
        const raw = localStorage.getItem(STORE_PREFIX + key);
        return raw ? JSON.parse(raw) : null;
      },
      async set(key, value) {
        localStorage.setItem(STORE_PREFIX + key, JSON.stringify(value));
      },
      async delete(key) {
        localStorage.removeItem(STORE_PREFIX + key);
      },
    },
    auth: {
      async me() {
        return apiFetch("/api/v1/auth/me");
      },
      async switchPersona(userId) {
        return apiFetch("/api/v1/auth/dev-persona", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ user_id: userId }),
        });
      },
    },
    projects: {
      async list() {
        return apiFetch("/api/v1/projects");
      },
      async create(title) {
        return apiFetch("/api/v1/projects", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ title }),
        });
      },
      async open(projectId) {
        const detail = await apiFetch(`/api/v1/projects/${encodeURIComponent(projectId)}`);
        activeProjectId = projectId;
        return detail;
      },
      async commit(projectId, payload) {
        return apiFetch(`/api/v1/projects/${encodeURIComponent(projectId)}/commits`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
      },
      async revisions(projectId) {
        return apiFetch(`/api/v1/projects/${encodeURIComponent(projectId)}/revisions`);
      },
      async restore(projectId, generation) {
        return apiFetch(
          `/api/v1/projects/${encodeURIComponent(projectId)}/revisions/${generation}/restore`,
          { method: "POST" }
        );
      },
      async exportAudio(projectId, format = "wav") {
        return apiFetch(`/api/v1/projects/${encodeURIComponent(projectId)}/export`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ format }),
        });
      },
    },
    tools: {
      /** Runs a Studio tool on the server; `mirror: false` skips repeating it in the in-browser engine. */
      async execute(method, params = {}, { mirror = true } = {}) {
        if (!activeProjectId) throw new Error("No active project open");
        const res = await apiFetch(
          `/api/v1/projects/${encodeURIComponent(activeProjectId)}/tools/execute`,
          {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ method, params }),
          }
        );
        if (workletNode && mirror) {
          if (method === "generate_track" || method === "studio.track.generate") {
            await postWorkletRpc("studio.track.generate", params);
          } else if (method === "freeze_track" || method === "studio.track.freeze") {
            await postWorkletRpc("studio.track.freeze", params);
          } else if (method === "unfreeze_track" || method === "studio.track.unfreeze") {
            await postWorkletRpc("studio.track.unfreeze", params);
          } else if (method === "choose_plugin" || method === "studio.track.choose_plugin") {
            await postWorkletRpc("studio.track.choose_plugin", params);
          } else if (method === "create_scene" || method === "studio.scene.create") {
            await postWorkletRpc("studio.scene.create", params);
          } else if (method === "launch_scene" || method === "studio.scene.launch") {
            await postWorkletRpc("studio.scene.launch", params);
          }
        }
        return res;
      },
    },
    blobs: {
      async head(sha256) {
        const res = await fetch(`/api/v1/blobs/${encodeURIComponent(sha256)}`, {
          method: "HEAD",
          credentials: "same-origin",
        });
        return res.ok;
      },
      async upload(sha256, ext, kind, bytes) {
        return apiFetch(
          `/api/v1/blobs/${encodeURIComponent(sha256)}?ext=${encodeURIComponent(ext)}&kind=${encodeURIComponent(kind)}`,
          {
            method: "PUT",
            headers: { "Content-Type": "application/octet-stream" },
            body: bytes,
          }
        );
      },
      async download(sha256) {
        const res = await fetch(`/api/v1/blobs/${encodeURIComponent(sha256)}`, {
          credentials: "same-origin",
        });
        if (!res.ok) throw new Error(`Blob fetch failed (${res.status})`);
        return res.arrayBuffer();
      },
      async peaks(sha256) {
        const res = await apiFetch(`/api/v1/blobs/${encodeURIComponent(sha256)}/peaks`);
        return res.peaks || [];
      },
    },
    audio: {
      ensureWorklet,
      /** The page's AudioContext (after `ensureWorklet`). */
      context() {
        return audioCtx;
      },
      async play(toneHz = 220) {
        const node = await ensureWorklet();
        node.port.postMessage({ type: "play", toneHz });
      },
      stop() {
        if (workletNode) workletNode.port.postMessage({ type: "stop" });
      },
      setGain(value) {
        if (workletNode) workletNode.port.postMessage({ type: "gain", value });
      },
      setMute(muted) {
        if (workletNode) workletNode.port.postMessage({ type: "mute", value: muted });
      },
      setEq(freqHz) {
        if (workletNode) workletNode.port.postMessage({ type: "eq", value: freqHz });
      },
      setDelayMix(mix) {
        if (workletNode) workletNode.port.postMessage({ type: "delayMix", value: mix });
      },
      async noteOn(key, velocity) {
        const node = await ensureWorklet();
        node.port.postMessage({ type: "noteOn", key, velocity });
      },
      noteOff(key) {
        if (workletNode) workletNode.port.postMessage({ type: "noteOff", key });
      },
      async setupTimeline(bars = 2, bpm = 120) {
        await postWorkletRpc("studio.timeline.setup", { bars, bpm });
      },
      async loadDynamicPlugin(gain = 0.5) {
        const node = await ensureWorklet();
        const resp = await fetch("/plugins/familiar_gain.wasm", { credentials: "same-origin" });
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const wasmBytes = await resp.arrayBuffer();
        node.port.postMessage({ type: "loadPluginWasm", id: "familiar:gain", wasmBytes, gain }, [wasmBytes]);
      },
      async armMic() {
        const node = await ensureWorklet();
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        const src = audioCtx.createMediaStreamSource(stream);
        src.connect(node);
        node.port.postMessage({ type: "recordArm", armed: true });
      },
      async commitTake(name = "Mic Take") {
        await postWorkletRpc("studio.record.commit", { name });
      },
    },
    opfs: {
      writeDraft: (filename, payload) => callOpfs("write", filename, payload),
      readDraft: (filename) => callOpfs("read", filename),
    },
  };

  if (typeof window !== "undefined") {
    window.electronAPI = bridge;
    window.studioHostBridge = bridge;
  }
  return bridge;
}
