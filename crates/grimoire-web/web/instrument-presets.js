// Preset library for web instruments (MIT, main thread or Worker): the instrument's preset manifest, verified
// downloads, a content-addressed cache and role-aware shuffling.
//
// The manifest (`preset-manifest.json`, schema 1, written by the instrument's build, e.g. Surge's
// scripts/build_preset_manifest.py) lists each preset's `id`, `name`, `category`, `role`, `fxpPath`, `sha256`,
// `sizeBytes`, `requiredAssets` (paths into `assets`) and `shuffleEligible`. Paths are relative to the manifest's URL.
// Preset files are data the instrument loads at runtime; nothing here links to the instrument.
//
//   const lib = new PresetLibrary({ manifestUrl: "/patches/preset-manifest.json", cache: new IdbPresetCache() });
//   await lib.load();
//   const pick = lib.shuffle({ role: "pad", exclude: currentId });
//   const { preset, assets } = await lib.fetchPreset(pick.id);
//   await host.loadPreset(preset, { assets });

export const PRESET_MANIFEST_SCHEMA = 1;

/** Lower-case hex SHA-256 of `bytes` (ArrayBuffer or view), with WebCrypto. */
export async function sha256Hex(bytes, subtle = globalThis.crypto && globalThis.crypto.subtle) {
  if (!subtle) throw new Error("SHA-256 needs WebCrypto (crypto.subtle): serve the page over https or localhost");
  const digest = new Uint8Array(await subtle.digest("SHA-256", bytes));
  let hex = "";
  for (const b of digest) hex += b.toString(16).padStart(2, "0");
  return hex;
}

export class PresetIntegrityError extends Error {
  constructor(url, expected, actual) {
    super(`${url}: SHA-256 ${actual} does not match the manifest's ${expected}`);
    this.name = "PresetIntegrityError";
    this.url = url;
  }
}

/** A cache in memory, keyed by SHA-256 (tests, or pages without IndexedDB). */
export class MemoryPresetCache {
  constructor() {
    this.map = new Map();
  }
  async get(sha) {
    return this.map.get(sha) || null;
  }
  async put(sha, bytes) {
    this.map.set(sha, bytes.slice(0));
  }
}

/**
 * A persistent cache in IndexedDB, keyed by SHA-256: a preset fetched once loads offline afterwards, and a changed
 * preset is a new key. Any failure (private browsing, quota) degrades to no caching.
 */
export class IdbPresetCache {
  constructor({ dbName = "grimoire-presets", store = "blobs", indexedDB = globalThis.indexedDB } = {}) {
    this.store = store;
    this.db = null;
    this.opening = indexedDB
      ? new Promise((resolve) => {
          const req = indexedDB.open(dbName, 1);
          req.onupgradeneeded = () => req.result.createObjectStore(store);
          req.onsuccess = () => resolve((this.db = req.result));
          req.onerror = () => resolve(null);
        })
      : Promise.resolve(null);
  }

  async tx(mode, fn) {
    const db = await this.opening;
    if (!db) return null;
    return new Promise((resolve) => {
      try {
        const t = db.transaction(this.store, mode);
        const req = fn(t.objectStore(this.store));
        t.oncomplete = () => resolve(req.result ?? null);
        t.onerror = t.onabort = () => resolve(null);
      } catch {
        resolve(null);
      }
    });
  }

  async get(sha) {
    const v = await this.tx("readonly", (s) => s.get(sha));
    return v instanceof ArrayBuffer ? v : null;
  }

  async put(sha, bytes) {
    await this.tx("readwrite", (s) => s.put(bytes.slice(0), sha));
  }
}

export class PresetLibrary {
  /**
   * @param o.manifestUrl URL of preset-manifest.json (relative URLs resolve against the page)
   * @param o.fetch       fetch implementation (default: globalThis.fetch)
   * @param o.cache       { get(sha) -> ArrayBuffer|null, put(sha, ArrayBuffer) }, e.g. IdbPresetCache; optional
   * @param o.random      () -> [0, 1), for shuffle (default: Math.random)
   * @param o.subtle      WebCrypto SubtleCrypto (default: globalThis.crypto.subtle)
   */
  constructor(o) {
    this.o = { fetch: globalThis.fetch && globalThis.fetch.bind(globalThis), random: Math.random, ...o };
    const base = typeof location !== "undefined" ? location.href : "http://localhost/";
    this.manifestUrl = new URL(o.manifestUrl, base);
    this.manifest = null;
    this.byId = new Map();
  }

  async load() {
    const resp = await this.o.fetch(this.manifestUrl.href);
    if (!resp.ok) throw new Error(`${this.manifestUrl.href}: HTTP ${resp.status}`);
    this.useManifest(await resp.json());
    return this.manifest;
  }

  useManifest(m) {
    if (!m || m.schemaVersion !== PRESET_MANIFEST_SCHEMA || !Array.isArray(m.presets)) {
      throw new Error(`not a preset manifest of schema ${PRESET_MANIFEST_SCHEMA}`);
    }
    this.manifest = m;
    this.byId = new Map(m.presets.map((p) => [p.id, p]));
  }

  get(id) {
    return this.byId.get(id) || null;
  }

  /**
   * Presets matching every given field (`role`, `category`, `source`, and case-insensitive substring `query`/`search`)
   * and, unless `all`, shuffle-eligible.
   */
  list({ role, category, source, query, search, all = false } = {}) {
    if (!this.manifest) throw new Error("call load() first");
    const needle = String(query ?? search ?? "").trim().toLowerCase();
    return this.manifest.presets.filter(
      (p) =>
        (all || p.shuffleEligible) &&
        (role === undefined || p.role === role) &&
        (category === undefined || p.category === category) &&
        (source === undefined || p.source === source) &&
        (!needle ||
          [p.name, p.category, p.role, p.id, p.fxpPath].some(
            (v) => typeof v === "string" && v.toLowerCase().includes(needle),
          )),
    );
  }

  /** Role names with their count of shuffle-eligible presets, most first. */
  roles() {
    const counts = new Map();
    for (const p of this.list()) counts.set(p.role, (counts.get(p.role) || 0) + 1);
    return [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  }

  /**
   * Category names with their count of matching presets (shuffle-eligible unless `all`), most first.
   * Pass `{ role }` to count categories within a specific role.
   */
  categories({ role, source, all = false } = {}) {
    const counts = new Map();
    for (const p of this.list({ role, source, all })) {
      if (p.category) counts.set(p.category, (counts.get(p.category) || 0) + 1);
    }
    return [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  }

  /**
   * A random shuffle-eligible preset matching the given `role`, `category`, `source` and `query`/`search`, never
   * `exclude` (the one playing) unless it is the only one. Returns null if none match.
   */
  shuffle({ role, category, source, query, search, exclude } = {}) {
    const pool = this.list({ role, category, source, query, search });
    const others = pool.length > 1 ? pool.filter((p) => p.id !== exclude) : pool;
    if (others.length === 0) return null;
    return others[Math.min(others.length - 1, Math.floor(this.o.random() * others.length))];
  }

  /**
   * Picks a role-matched default preset when opening or switching instruments: tries the requested filters first,
   * falls back to `"pad"`, then any shuffle-eligible preset, then the first manifest entry.
   */
  pickDefault({ role = "pad", category, query, search } = {}) {
    return (
      this.shuffle({ role: role || undefined, category, query, search }) ||
      (role && role !== "pad" ? this.shuffle({ role: "pad" }) : null) ||
      this.shuffle() ||
      this.list({ all: true })[0] ||
      null
    );
  }

  url(rel) {
    return new URL(rel, this.manifestUrl).href;
  }

  /** Bytes of `rel` (relative to the manifest), checked against `sha256`; from the cache when it has them. */
  async fetchVerified(rel, sha256) {
    const { cache } = this.o;
    if (cache && sha256) {
      const hit = await cache.get(sha256);
      if (hit) return hit;
    }
    const url = this.url(rel);
    const resp = await this.o.fetch(url);
    if (!resp.ok) throw new Error(`${url}: HTTP ${resp.status}`);
    const bytes = await resp.arrayBuffer();
    if (sha256) {
      const actual = await sha256Hex(bytes, this.o.subtle);
      if (actual !== sha256) throw new PresetIntegrityError(url, sha256, actual);
      if (cache) await cache.put(sha256, bytes);
    }
    return bytes;
  }

  /**
   * The preset `id` and the assets it needs, ready for WorkerInstrumentHost.loadPreset(preset, { assets }):
   * { entry, preset: ArrayBuffer, assets: [{ path, bytes }] }.
   */
  async fetchPreset(id) {
    const entry = this.get(id);
    if (!entry) throw new Error(`unknown preset ${id}`);
    const assetMeta = (this.manifest && this.manifest.assets) || {};
    const [preset, ...assetBytes] = await Promise.all([
      this.fetchVerified(entry.fxpPath, entry.sha256),
      ...(entry.requiredAssets || []).map((path) =>
        this.fetchVerified(path, assetMeta[path] && assetMeta[path].sha256),
      ),
    ]);
    const assets = (entry.requiredAssets || []).map((path, i) => ({ path, bytes: assetBytes[i] }));
    return { entry, preset, assets };
  }
}
