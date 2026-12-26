# Grimoire

<p align="center">
  <img src="docs/images/daw-engine.png" alt="Grimoire illustration for the Signals &amp; Sorcery DAW engine" width="540">
</p>

**The headless Rust DAW engine of Signals & Sorcery.** Start here to see how the audio components fit together.

**Status: [Developer preview](https://signalsandsorcery.com/components/#what-the-status-means).** It runs, and its protocol is still growing: the place to explore it and to build with us.

> **Current scope (2026-12-26):** `grimoire-core` is an early sans-I/O architecture prototype whose current `render_block` outputs a 440 Hz placeholder sine tone, and `grimoire-rpc` implements an initial 5-method surface (`transport.play` etc.). Desktop Lab ships its own native engine while Grimoire's full audio graph, streaming, and storage integrations are built out.

Part of [Signals & Sorcery](https://signalsandsorcery.com/), a platform for creating and playing interactive music. Grimoire is the engine that assembles its open-source audio components, and a separate UI can drive it over JSON-RPC.

[Engine guide](https://signalsandsorcery.com/components/grimoire-daw-engine/) · [Component catalog](https://signalsandsorcery.com/components/) · [Build an audio app](https://signalsandsorcery.com/build-audio-apps/) · [Lab](https://github.com/signalsandsorcery/studio)

## Start with the source

The checked-in source is the current reference for the supported methods.

| Entry point | What it contains |
| --- | --- |
| [Engine core](crates/grimoire-core/) | Rust engine code and tests. |
| [JSON-RPC layer](crates/grimoire-rpc/src/lib.rs) | Request handling and the supported headless methods. |
| [Tapestry bridge](crates/grimoire-tapestry-bridge/) | Integration between the engine and session data. |
| [Browser version](crates/grimoire-web/) | The engine in WebAssembly and an AudioWorklet. |
| [Local HTTP server](crates/grimoire-saas-server/src/main.rs) | The developer server entry point. |
| [Gain example](crates/familiar-gain-wasm/) | An example WebAssembly processor. |

The engine core is on [crates.io](https://crates.io/crates/grimoire-core): `cargo add grimoire-core`. The other crates are used from this repository. To build it, clone it into an empty folder and let a script put the repositories it needs beside it, each at its pinned commit:

```sh
mkdir grimoire && cd grimoire
git clone https://github.com/signalsandsorcery/grimoire-daw-engine
cd grimoire-daw-engine
bash .github/siblings.sh checkout
cargo test --workspace --locked
```

The repository pins its Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml). See the [workspace manifest](Cargo.toml) and [lockfile](Cargo.lock) before building or pinning a dependency.

## Explore the ecosystem

| Area | Related projects |
| --- | --- |
| Realtime contracts and musical time | [Runecraft](https://github.com/signalsandsorcery/runecraft-audio-core), [Orrery](https://github.com/signalsandsorcery/orrery-musical-time) |
| Devices, signal flow and effects | [Aethergate](https://github.com/signalsandsorcery/aethergate-audio-platform), [Leyline](https://github.com/signalsandsorcery/leyline-audio-graph), [Cantrips](https://github.com/signalsandsorcery/cantrips-audio-dsp), [Summoner](https://github.com/signalsandsorcery/summoner-plugin-host) |
| Media, sessions and timelines | [Scriptorium](https://github.com/signalsandsorcery/scriptorium-audio-media), [Tapestry](https://github.com/signalsandsorcery/tapestry-session-model), [Procession](https://github.com/signalsandsorcery/procession-timeline-engine) |
| Extensions and controls | [Familiar](https://github.com/signalsandsorcery/familiar-plugin-sdk), [Glyphwork](https://github.com/signalsandsorcery/glyphwork-audio-ui) |

For the desktop DAW, see [Lab source](https://github.com/signalsandsorcery/studio) and [Desktop Lab installers](https://signalsandsorcery.com/downloads/). For interactive playback, see [Minstrel](https://github.com/signalsandsorcery/minstrel-audio-player) and the [interactive music contract](https://github.com/signalsandsorcery/runepact-contract).

## License

MIT. See [LICENSE](LICENSE).
