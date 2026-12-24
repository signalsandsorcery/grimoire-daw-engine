# grimoire-web

The browser prototype: the Grimoire engine compiled to WebAssembly and run in an `AudioWorklet`, a page that drives
it (`web/`), and `grimoire-web-serve`, a small local server that sends the headers a cross-origin-isolated page needs
(`Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Embedder-Policy: require-corp`).

## Web instruments (Surge XT)

A web instrument is a synthesizer built against Familiar's web instrument ABI (`WEB_INSTRUMENT_ABI_V1`) as its own
Emscripten module. The first is the Surge XT port, [surge-wasm-headless](https://github.com/signalsandsorcery/surge-wasm-headless)
(GPL-3.0-or-later). The page fetches it at runtime from the URLs in the engine's plugin catalog (`surge-xt-wasm`,
a `summoner_web::WebPluginSource::WebInstrument`); nothing of it is compiled into this crate or bundled with the page.

| File | Runs on | Does |
| --- | --- | --- |
| `web/instrument-slot.js` | any thread | Loads an instrument through `globalThis.webInstruments`, renders 128-frame quanta, swaps presets with an equal-power crossfade, renders offline. |
| `web/instrument-worker.js` | a Worker | One instrument and preset, rendering ahead into an Aethergate `AudioRing` (or offline for a freeze). |
| `web/instrument-host.js` | main thread | `WorkerInstrumentHost`: a preset change loads on a new Worker while the old one plays, then the worklet crossfades; `freeze()` renders offline; `stop()` fades out. |
| `web/instrument-presets.js` | main thread | `PresetLibrary`: the instrument's `preset-manifest.json`, SHA-256-verified downloads, an IndexedDB cache keyed by hash, and `shuffle({ role, category, exclude })`. |
| `web/worklet.js` | `AudioWorklet` | The engine; plays Worker rings (`instrumentRing`, `instrumentStop`) and takes a freeze's audio (`freezePcm`). |

In the page, the **Surge XT** card creates a Surge track (`studio.track.generate` with `pluginId: "surge-xt-wasm"`,
whose reply carries the instrument's URLs), loads a first pad, and offers a preset list by role, **Shuffle**, a held
C4 (and WebMIDI), and **❄ Freeze**, which renders a two-bar phrase offline into the track's frozen stem
(`grimoire_freeze_track_pcm`) and stops the live synth. The engine records each preset choice
(`studio.track.choose_preset`, with a generation so stale loads are dropped); `Save OPFS Snapshot` keeps each track's
plugin and preset.

The engine never renders a web instrument's sound itself (`WebTrack::host_rendered`); `studio.track.freeze` refuses
such a track, and `grimoire-saas-server` takes its freeze as an uploaded blob (`blobSha256`).

`grimoire-saas-server` hosts the same bundle on its own origin, with the same variables: `/plugins/<file>` from
`GRIMOIRE_WEB_INSTRUMENTS` (flat, no subdirectories) and `/patches/<path>` from `GRIMOIRE_WEB_PRESETS`, both
path-checked and with the COOP/COEP headers. A cross-origin-isolated page cannot load GitHub release assets
directly, so a deployment copies the release's `plugins/` and `patches/` beside the server.

Its page (`crates/grimoire-saas-server/web/`) has a **Surge XT** card too: the server records the track
(`generate_track`) and each preset (`choose_preset`); **❄ Freeze & Upload Stem** renders the phrase offline, encodes
it as WAV, uploads it to the blob store (`PUT /api/v1/blobs/<sha256>`) and freezes the track with it
(`freeze_track` with `blobSha256`), so the stem is saved with the project and its revisions. The server also serves
the instrument modules (`/instrument-*.js`) and Aethergate's ring (`/lib/render-ring.js`, from the sibling checkout
or `AETHERGATE_RING_JS`).

### Run it locally

1. Build the engine and the server:

   ```sh
   rustup target add wasm32-unknown-unknown
   cargo build --release --target wasm32-unknown-unknown -p grimoire-web -p familiar-gain-wasm
   cargo build -p grimoire-web --bin grimoire-web-serve
   ```

2. Get Surge XT for the web and its factory presets. The simplest way is a release of `surge-wasm-headless`
   (GPL-3.0-or-later). The script checks the archive and every file, then prints the two variables to export:

   ```sh
   crates/grimoire-web/scripts/fetch-surge-web.sh 0.1.0
   ```

   Or build from source in a `surge-wasm-headless` checkout with Emscripten: run `./scripts/build-wasm.sh`, then
   `./scripts/package-web-release.sh <version>`, and unpack `dist-web/surge-web-<version>.tar.gz`. Either way you
   get `plugins/` (the instrument) and `patches/` (the manifest and only the factory presets it lists; third-party
   patches have their own licences).

3. Point the server at them: `GRIMOIRE_WEB_INSTRUMENTS=<bundle>/plugins` and `GRIMOIRE_WEB_PRESETS=<bundle>/patches`.

4. Build the Glyphwork UI kit, checked out beside this repository (the server serves its `dist/index.js` as
   `/glyphwork.js`; without it the page does not start):

   ```sh
   cd ../glyphwork-audio-ui
   npx -y -p typescript@5 tsc -p . --outDir dist --noEmit false --declaration false
   ```

5. Serve, with the Aethergate checkout beside this repository (or `AETHERGATE_RING_JS` pointing at its
   `crates/aethergate-web/js/render-ring.js`). Set `GRIMOIRE_WEB_LOG=1` to print each request and its status:

   ```sh
   GRIMOIRE_WEB_INSTRUMENTS=~/.cache/grimoire/surge-web/surge-web-0.1.0/plugins \
   GRIMOIRE_WEB_PRESETS=~/.cache/grimoire/surge-web/surge-web-0.1.0/patches \
     target/debug/grimoire-web-serve 127.0.0.1:8787
   ```

   It serves `/plugins/<file>` from `GRIMOIRE_WEB_INSTRUMENTS`, `/patches/<path>` from `GRIMOIRE_WEB_PRESETS` and
   `/lib/render-ring.js` from Aethergate.

6. Open `http://localhost:8787/` in Chrome or Firefox. A page from another machine is not cross-origin-isolated over
   plain http, so when the server runs on a remote machine, tunnel the port and open it as `localhost` on your own
   machine:

   ```sh
   ssh -L 8787:127.0.0.1:8787 you@build-machine
   ```

   Click **Play**, then **New Surge Track**. `/instrument-check.html` and `/instrument-swap-check.html` test the slot
   in a real `AudioWorklet` and the Worker preset swap (underruns, largest sample step, load times).

### Tests

```sh
node --test crates/grimoire-web/web/instrument-slot.test.mjs crates/grimoire-web/web/instrument-host.test.mjs \
  crates/grimoire-web/web/instrument-presets.test.mjs
```

The tests that need the real instrument run when `SURGE_HEADLESS_DIR` (the build directory) and `SURGE_PATCHES` (its
factory patches) are set; `SURGE_PRESET_MANIFEST` (a staged `preset-manifest.json`) also verifies every preset.
