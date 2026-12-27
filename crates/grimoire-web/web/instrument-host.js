// Worker instrument host (MIT, main thread): glitch-free preset changes for a web instrument.
//
// Each preset runs in its own Worker (instrument-worker.js) rendering ahead into an Aethergate AudioRing. To
// change preset, a new Worker loads it while the old one keeps playing; once the new ring is filled, the
// worklet crossfades to it and the old Worker is stopped. The audio thread never parses a preset.
//
// Needs a cross-origin-isolated page (COOP: same-origin, COEP: require-corp) for SharedArrayBuffer, and the
// worklet to have the Aethergate ring module added (audioWorklet.addModule(ringUrl)) and to handle
// { type: "instrumentRing", ring, id }, reporting { type: "instrumentRingRetired", ids }; pass those messages to
// handleMessage(). Latency is the ring target (default 512 frames, about 11 ms at 48 kHz).

export const DEFAULT_WEB_INSTRUMENT_ID = "surge-xt-wasm";

const KNOWN_INSTRUMENT_LABELS = {
  "surge-xt-wasm": "Surge XT",
  "surge-xt": "Surge XT",
  "obxf-wasm": "OB-Xf",
  obxf: "OB-Xf",
  "ob-xf": "OB-Xf",
  "msfa-wasm": "MSFA FM",
  msfa: "MSFA FM",
  "open303-wasm": "Open303",
  open303: "Open303",
  "sfizz-wasm": "sfizz",
  sfizz: "sfizz",
  "eurorack-wasm": "Eurorack DSP",
  "eurorack-plaits-wasm": "Eurorack Plaits",
  plaits: "Eurorack Plaits",
  "eurorack-rings-wasm": "Eurorack Rings",
  rings: "Eurorack Rings",
  "eurorack-elements-wasm": "Eurorack Elements",
  elements: "Eurorack Elements",
  "eurorack-clouds-wasm": "Eurorack Clouds",
  clouds: "Eurorack Clouds",
};

const SPDX_PATTERN =
  /\b(AGPL-3\.0-or-later|AGPL-3\.0-only|GPL-3\.0-or-later|GPL-3\.0-only|GPL-2\.0-or-later|GPL-2\.0-only|LGPL-3\.0-or-later|LGPL-3\.0-only|LGPL-2\.1-or-later|LGPL-2\.1-only|Apache-2\.0|BSD-3-Clause|BSD-2-Clause|MPL-2\.0|MIT|ISC)\b/;

function safeHttpUrl(value) {
  if (typeof value !== "string" || !value.trim()) return null;
  try {
    const u = new URL(value.trim());
    return u.protocol === "https:" || u.protocol === "http:" ? u.href.replace(/\/$/, "") : null;
  } catch {
    return null;
  }
}

/** Human-readable display name for a web-instrument catalog entry. */
export function formatInstrumentLabel(entry) {
  if (!entry) return "Web Instrument";
  if (typeof entry.name === "string" && entry.name.trim()) return entry.name.trim();
  const known = KNOWN_INSTRUMENT_LABELS[entry.id] || KNOWN_INSTRUMENT_LABELS[entry.instrumentId];
  if (known) return known;
  const raw = String(entry.instrumentId || entry.id || "Web Instrument").replace(/-wasm$/i, "");
  return raw
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

/**
 * Extracts loadable `webInstrument` / `web-instrument` entries from a plugin catalog (`bridge.plugins.list()`),
 * defaulting `defaultId` to `preferredId` (`surge-xt-wasm`) when present.
 */
export function webInstrumentsFromCatalog(catalog, preferredId = DEFAULT_WEB_INSTRUMENT_ID) {
  const list = Array.isArray(catalog) ? catalog : (catalog && Array.isArray(catalog.plugins) ? catalog.plugins : []);
  const instruments = list
    .filter(
      (p) =>
        p &&
        (p.kind === "webInstrument" || p.kind === "web-instrument") &&
        p.loadable !== false &&
        typeof p.id === "string",
    )
    .map((p) => ({
      ...p,
      label: formatInstrumentLabel(p),
      moduleUrl: p.url || p.moduleUrl || null,
    }));
  const defaultEntry = instruments.find((p) => p.id === preferredId) || instruments[0] || null;
  return { instruments, defaultId: defaultEntry ? defaultEntry.id : null };
}

/**
 * Parses the single-line string returned by `wasm_synth_source_info()` (license, Corresponding Source repository
 * URL, and build commit SHA) with optional catalog fallbacks (`{ license, sourceUrl }`).
 */
export function parseSourceInfo(sourceInfo, fallback = {}) {
  const raw = typeof sourceInfo === "string" && sourceInfo.trim() ? sourceInfo.trim() : null;
  let urlToken = null;
  if (raw) {
    const m = raw.match(/https?:\/\/[^\s)]+/);
    if (m) urlToken = m[0].replace(/[.,;]+$/, "");
  }
  const repoUrl = safeHttpUrl(urlToken) || safeHttpUrl(fallback.sourceUrl);
  let license = null;
  if (raw) {
    const spdx = raw.match(SPDX_PATTERN);
    if (spdx) license = spdx[1];
  }
  if (!license && typeof fallback.license === "string" && fallback.license.trim()) {
    license = fallback.license.trim();
  }
  let commit = null;
  if (raw) {
    const withoutUrl = urlToken ? raw.replace(urlToken, " ") : raw;
    const shaMatch = withoutUrl.match(/\b([0-9a-f]{7,40})\b/i);
    if (shaMatch) commit = shaMatch[1].toLowerCase();
  }
  let sourceUrl = repoUrl;
  if (repoUrl && commit && /^https:\/\/github\.com\/[^/]+\/[^/]+$/i.test(repoUrl)) {
    sourceUrl = `${repoUrl}/tree/${commit}`;
  }
  return {
    raw,
    license,
    repoUrl,
    commit,
    sourceUrl,
    noWarranty:
      'Provided "AS IS", without warranty of any kind, express or implied (including merchantability or fitness for a particular purpose; see applicable open-source license).',
    nonAffiliation: "Unofficial headless WebAssembly build — not affiliated with upstream trademark owners",
  };
}

export class WorkerInstrumentHost {
  /**
   * @param o.ring         the Aethergate ring module (import(ringUrl))
   * @param o.ringUrl      its URL, for the Workers
   * @param o.port         the worklet node's MessagePort
   * @param o.workerUrl    URL of instrument-worker.js
   * @param o.registerUrl  URL of the instrument's registration module (loaded at runtime, never bundled)
   * @param o.id           the instrument's registry id
   * @param o.wasmModule   compiled WebAssembly.Module of the instrument
   * @param o.onSourceInfo optional callback receiving `sourceInfo` when an active Worker reports `ready`
   */
  constructor(o) {
    if (typeof SharedArrayBuffer === "undefined" || (typeof crossOriginIsolated !== "undefined" && !crossOriginIsolated)) {
      throw new Error("Worker instruments need a cross-origin-isolated page (COOP: same-origin, COEP: require-corp)");
    }
    this.o = { targetFrames: 512, ringFrames: 4096, polyphony: 16, ...o };
    this.createWorker = o.createWorker || ((url) => new Worker(url, { type: "module" }));
    this.generation = 0;
    this.live = new Map(); // id -> { worker, events }
    this.current = null; // id whose events get new MIDI
    this.held = new Map(); // "channel:key" -> [status, key, velocity]
    this.sourceInfo = null; // latest wasm_synth_source_info() string from an active Worker
  }

  startMessage(extra) {
    const o = this.o;
    return {
      ringUrl: o.ringUrl,
      registerUrl: o.registerUrl,
      slotUrl: o.slotUrl,
      id: o.id,
      wasmModule: o.wasmModule,
      sampleRate: o.sampleRate,
      polyphony: o.polyphony,
      ...extra,
    };
  }

  /** Runs `msg` on a fresh Worker and resolves with its first reply of type `want`. */
  spawn(msg, want) {
    const worker = this.createWorker(this.o.workerUrl);
    const reply = new Promise((resolve, reject) => {
      worker.onmessage = (ev) => {
        const m = ev.data || {};
        if (m.type === want) resolve(m);
        else if (m.type === "error") reject(new Error(m.message));
        else if (m.type === "fault" && this.o.onFault) this.o.onFault(m.message);
      };
      worker.onerror = (e) => reject(e instanceof Error ? e : new Error(e.message || "worker failed"));
    });
    worker.postMessage(msg);
    return { worker, reply };
  }

  /**
   * Loads `preset` (ArrayBuffer) on a new Worker and crossfades to it once filled. Resolves with the Worker's
   * ready report, plus `superseded: true` if a later loadPreset won meanwhile (this one is then discarded).
   */
  async loadPreset(preset, { assets = [], polyphony } = {}) {
    const { ring, ringFrames, targetFrames } = this.o;
    const id = ++this.generation;
    const ringSab = ring.createAudioRingBuffer(ringFrames);
    const eventsSab = ring.createEventRingBuffer(1024);
    const msg = this.startMessage({ type: "start", ring: ringSab, events: eventsSab, preset, assets, targetFrames });
    if (polyphony) msg.polyphony = polyphony;
    const { worker, reply } = this.spawn(msg, "ready");
    let ready;
    try {
      ready = await reply;
    } catch (e) {
      worker.terminate();
      throw e;
    }
    if (id !== this.generation) {
      worker.postMessage({ type: "stop" });
      return { ...ready, superseded: true };
    }
    this.sourceInfo = ready.sourceInfo ?? null;
    if (typeof this.o.onSourceInfo === "function") this.o.onSourceInfo(this.sourceInfo);
    const events = new ring.EventRing(eventsSab);
    // Notes still held carry over onto the new sound.
    for (const [status, key, velocity] of this.held.values()) events.push(ring.ASAP, status, key, velocity);
    this.live.set(id, { worker, events });
    this.current = id;
    this.o.port.postMessage({ type: "instrumentRing", ring: ringSab, id });
    return { ...ready, id };
  }

  /** Sends one MIDI 1.0 message to the instrument being heard (or about to be). */
  midi(status, data1, data2, frame = this.o.ring.ASAP) {
    const type = status & 0xf0;
    const k = `${status & 0x0f}:${data1}`;
    if (type === 0x90 && data2 > 0) this.held.set(k, [status, data1, data2]);
    else if (type === 0x80 || type === 0x90) this.held.delete(k);
    else if (type === 0xb0 && (data1 === 123 || data1 === 120)) this.held.clear();
    const live = this.live.get(this.current);
    return live ? live.events.push(frame, status, data1, data2) : false;
  }

  noteOn(key, velocity = 100, channel = 0) {
    return this.midi(0x90 | channel, key, velocity);
  }

  noteOff(key, channel = 0) {
    return this.midi(0x80 | channel, key, 0);
  }

  /** Pass the worklet's messages here; returns true if it was one of this host's. */
  handleMessage(msg) {
    if (!msg || msg.type !== "instrumentRingRetired") return false;
    for (const id of msg.ids) this.retire(id);
    return true;
  }

  retire(id) {
    const live = this.live.get(id);
    if (!live) return;
    this.live.delete(id);
    live.worker.postMessage({ type: "stop" });
  }

  /**
   * Renders `seconds` of `preset` offline on its own Worker (a track freeze/bounce) without touching what is
   * playing. `events`: [[frame, status, data1, data2], ...]. Resolves with { left, right, renderMs }.
   */
  async freeze(preset, seconds, events = [], { assets = [] } = {}) {
    const { worker, reply } = this.spawn(this.startMessage({ type: "freeze", preset, assets, seconds, events }), "frozen");
    try {
      return await reply;
    } finally {
      worker.terminate();
    }
  }

  /**
   * Fades the instrument out (the worklet's "instrumentStop") and drops any load still in flight; the Workers stop
   * once the worklet reports their rings retired. A later loadPreset starts it again. Use it when the track is
   * frozen or muted for good.
   */
  stop() {
    this.generation++;
    this.held.clear();
    this.current = null;
    this.o.port.postMessage({ type: "instrumentStop" });
  }

  /** Stops every Worker; the worklet keeps whatever it holds silent once the rings close. */
  dispose() {
    for (const id of [...this.live.keys()]) this.retire(id);
    this.current = null;
  }
}
