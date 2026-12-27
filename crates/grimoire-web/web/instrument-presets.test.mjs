// Tests for instrument-presets.js. Run: node --test crates/grimoire-web/web/instrument-presets.test.mjs
//
// With SURGE_PATCHES (a Surge factory patches directory) and SURGE_PRESET_MANIFEST (its preset-manifest.json, from
// surge-wasm-headless's scripts/build_preset_manifest.py) set, every preset in the real manifest is also fetched
// and verified.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";

import { MemoryPresetCache, PresetIntegrityError, PresetLibrary, sha256Hex } from "./instrument-presets.js";

const sha = (b) => createHash("sha256").update(Buffer.from(b)).digest("hex");
const bytes = (s) => new TextEncoder().encode(s).buffer;

function fakeServer(files) {
  const calls = [];
  const fetch = async (url) => {
    calls.push(url);
    const path = new URL(url).pathname;
    if (!(path in files)) return { ok: false, status: 404 };
    const body = files[path];
    return {
      ok: true,
      status: 200,
      json: async () => JSON.parse(new TextDecoder().decode(body)),
      arrayBuffer: async () => body.slice(0),
    };
  };
  return { fetch, calls };
}

function manifest(presets, assets = {}) {
  return bytes(JSON.stringify({ schemaVersion: 1, engine: "test", presets, assets }));
}

const padA = bytes("pad a");
const padB = bytes("pad b");
const bass = bytes("bass");
const wt = bytes("wavetable");
const entries = [
  { id: "f/pad-a", role: "pad", category: "Pad", source: "factory", fxpPath: "p/Pad A.fxp", sha256: sha(padA), requiredAssets: [], shuffleEligible: true },
  { id: "f/pad-b", role: "pad", category: "Pad", source: "factory", fxpPath: "p/pad-b.fxp", sha256: sha(padB), requiredAssets: ["wavetables/x.wt"], shuffleEligible: true },
  { id: "f/bass", role: "bass", category: "Bass", source: "factory", fxpPath: "p/bass.fxp", sha256: sha(bass), requiredAssets: [], shuffleEligible: true },
  { id: "f/init", role: "template", category: "Templates", source: "factory", fxpPath: "p/init.fxp", sha256: sha(bass), requiredAssets: [], shuffleEligible: false },
];
const files = {
  "/patches/preset-manifest.json": manifest(entries, { "wavetables/x.wt": { sha256: sha(wt), sizeBytes: 9 } }),
  "/patches/p/Pad%20A.fxp": padA,
  "/patches/p/pad-b.fxp": padB,
  "/patches/p/bass.fxp": bass,
  "/patches/wavetables/x.wt": wt,
};

test("loads a manifest, lists and shuffles shuffle-eligible presets by role", async () => {
  const { fetch } = fakeServer(files);
  let r = 0;
  const lib = new PresetLibrary({ manifestUrl: "http://h/patches/preset-manifest.json", fetch, random: () => r });
  await lib.load();
  assert.deepEqual(lib.roles(), [["pad", 2], ["bass", 1]]);
  assert.equal(lib.list().length, 3);
  assert.equal(lib.list({ all: true }).length, 4);
  assert.equal(lib.shuffle({ role: "pad" }).id, "f/pad-a");
  assert.equal(lib.shuffle({ role: "pad", exclude: "f/pad-a" }).id, "f/pad-b", "never the one playing");
  assert.equal(lib.shuffle({ role: "bass", exclude: "f/bass" }).id, "f/bass", "unless it is the only one");
  assert.equal(lib.shuffle({ role: "template" }), null, "templates are not shuffled");
  r = 0.9999;
  assert.equal(lib.shuffle({ category: "Pad" }).id, "f/pad-b");
});

test("fetches a preset with its assets, verifies them and serves them from the cache next time", async () => {
  const { fetch, calls } = fakeServer(files);
  const cache = new MemoryPresetCache();
  const lib = new PresetLibrary({ manifestUrl: "http://h/patches/preset-manifest.json", fetch, cache });
  await lib.load();
  const got = await lib.fetchPreset("f/pad-b");
  assert.equal(new TextDecoder().decode(got.preset), "pad b");
  assert.deepEqual(got.assets.map((a) => a.path), ["wavetables/x.wt"]);
  assert.equal(new TextDecoder().decode(got.assets[0].bytes), "wavetable");
  const n = calls.length;
  await lib.fetchPreset("f/pad-b");
  assert.equal(calls.length, n, "second load is from the cache");
  const a = await lib.fetchPreset("f/pad-a");
  assert.equal(new TextDecoder().decode(a.preset), "pad a", "a space in a path is escaped");
});

test("a preset whose bytes do not match the manifest is refused and not cached", async () => {
  const tampered = { ...files, "/patches/p/bass.fxp": bytes("not bass") };
  const { fetch } = fakeServer(tampered);
  const cache = new MemoryPresetCache();
  const lib = new PresetLibrary({ manifestUrl: "http://h/patches/preset-manifest.json", fetch, cache });
  await lib.load();
  await assert.rejects(lib.fetchPreset("f/bass"), PresetIntegrityError);
  assert.equal(cache.map.size, 0);
  await assert.rejects(lib.fetchPreset("nope"), /unknown preset/);
});

test("a document that is not a schema-1 manifest is refused", async () => {
  const { fetch } = fakeServer({ "/m.json": bytes(JSON.stringify({ schemaVersion: 2, presets: [] })) });
  await assert.rejects(new PresetLibrary({ manifestUrl: "http://h/m.json", fetch }).load(), /schema 1/);
  const missing = new PresetLibrary({ manifestUrl: "http://h/none.json", fetch });
  await assert.rejects(missing.load(), /HTTP 404/);
});

test("lists categories, filters presets by category and search query, and picks role-matched defaults", async () => {
  const multiEntries = [
    {
      id: "f/warm-pad",
      name: "Warm Analog Pad",
      role: "pad",
      category: "Pads",
      source: "factory",
      fxpPath: "p/warm-pad.fxp",
      sha256: sha(padA),
      requiredAssets: [],
      shuffleEligible: true,
    },
    {
      id: "f/glass-pad",
      name: "Glass Bells",
      role: "pad",
      category: "Ambient",
      source: "factory",
      fxpPath: "p/glass.fxp",
      sha256: sha(padB),
      requiredAssets: [],
      shuffleEligible: true,
    },
    {
      id: "f/ shimmer-pad",
      name: "Shimmer Choir",
      role: "pad",
      category: "Pads",
      source: "factory",
      fxpPath: "p/shimmer.fxp",
      sha256: sha(padB),
      requiredAssets: [],
      shuffleEligible: true,
    },
    {
      id: "f/acid-bass",
      name: "Acid 303 Sub",
      role: "bass",
      category: "Bass",
      source: "factory",
      fxpPath: "p/acid.fxp",
      sha256: sha(bass),
      requiredAssets: [],
      shuffleEligible: true,
    },
    {
      id: "f/init-patch",
      name: "Init Patch",
      role: "template",
      category: "Templates",
      source: "factory",
      fxpPath: "p/init.fxp",
      sha256: sha(bass),
      requiredAssets: [],
      shuffleEligible: false,
    },
  ];
  const { fetch } = fakeServer({ "/m.json": manifest(multiEntries) });
  const lib = new PresetLibrary({ manifestUrl: "http://h/m.json", fetch, random: () => 0 });
  await lib.load();

  assert.deepEqual(lib.categories(), [
    ["Pads", 2],
    ["Ambient", 1],
    ["Bass", 1],
  ]);
  assert.deepEqual(lib.categories({ role: "pad" }), [
    ["Pads", 2],
    ["Ambient", 1],
  ]);
  assert.deepEqual(lib.categories({ role: "bass" }), [["Bass", 1]]);
  assert.deepEqual(lib.categories({ all: true }), [
    ["Pads", 2],
    ["Ambient", 1],
    ["Bass", 1],
    ["Templates", 1],
  ]);

  assert.deepEqual(
    lib.list({ category: "Pads" }).map((p) => p.id),
    ["f/warm-pad", "f/ shimmer-pad"],
  );
  assert.deepEqual(
    lib.list({ query: "BELLS" }).map((p) => p.id),
    ["f/glass-pad"],
  );
  assert.deepEqual(
    lib.list({ role: "pad", category: "Pads", query: "choir" }).map((p) => p.id),
    ["f/ shimmer-pad"],
  );
  assert.deepEqual(
    lib.list({ search: "303" }).map((p) => p.id),
    ["f/acid-bass"],
  );
  assert.deepEqual(lib.list({ role: "bass", query: "choir" }), []);

  assert.equal(
    lib.shuffle({ role: "pad", category: "Pads", exclude: "f/warm-pad" }).id,
    "f/ shimmer-pad",
  );
  assert.equal(
    lib.shuffle({ role: "pad", query: "bells" }).id,
    "f/glass-pad",
  );
  assert.equal(lib.shuffle({ role: "pad", query: "nonexistent" }), null);

  assert.equal(lib.pickDefault({ role: "bass" }).id, "f/acid-bass");
  assert.equal(lib.pickDefault({ role: "lead" }).role, "pad", "falls back to pad when requested role is absent");

  const bassOnly = new PresetLibrary({
    manifestUrl: "http://h/m.json",
    fetch: fakeServer({ "/m.json": manifest([multiEntries[3]]) }).fetch,
    random: () => 0,
  });
  await bassOnly.load();
  assert.equal(bassOnly.pickDefault({ role: "pad" }).id, "f/acid-bass", "falls back to any eligible preset when no pad exists");
});

const REAL = process.env.SURGE_PRESET_MANIFEST;
test("every preset in the real Surge manifest verifies", { skip: !REAL && "set SURGE_PRESET_MANIFEST" }, async () => {
  const root = dirname(REAL);
  const fetch = async (url) => {
    const path = decodeURIComponent(new URL(url).pathname);
    try {
      const body = await readFile(join(root, path));
      const ab = body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength);
      return { ok: true, status: 200, json: async () => JSON.parse(body), arrayBuffer: async () => ab };
    } catch {
      return { ok: false, status: 404 };
    }
  };
  const lib = new PresetLibrary({ manifestUrl: "file:///preset-manifest.json", fetch });
  await lib.load();
  for (const p of lib.list({ all: true })) {
    const { preset } = await lib.fetchPreset(p.id);
    assert.equal(await sha256Hex(preset), p.sha256);
  }
  assert.ok(lib.roles().length > 5);
});
