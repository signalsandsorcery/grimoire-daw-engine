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

## Component benchmarks

While `grimoire-core` itself is in developer preview, its underlying MIT Rust components are benchmarked individually on **Apple M4 (macOS, `rustc 1.100.1`, `opt-level = 3`, `lto = "thin"`)** against **Xiph `libFLAC`**, **`libsamplerate`**, and clean-room **`Apple clang 17.0.0 -O3 -std=c++17`** baselines at **48 kHz stereo**. Every entry reports the median alongside the exact reference scope.

| Component / workload | Safe Rust | Reference (`C`/`C++17`) | Comparison & honest scope |
| --- | ---: | ---: | --- |
| **`cantrips::resample`** `48 → 96 kHz` (blk=128) | **14.2 ns/out frame** (`1,468× RT`) | `SRC_SINC_MEDIUM` `61.7 ns` · `FASTEST` `32.6 ns` | **4.35× faster** than `MEDIUM`, **2.30×** vs `FASTEST` (48-tap Kaiser β=8.6, >85 dB stopband) |
| **`cantrips::resample`** `44.1 → 48 kHz` (blk=128) | **30.4 ns/out frame** (`685× RT`) | `SRC_SINC_MEDIUM` `61.0 ns` · `FASTEST` `33.5 ns` | **2.01× faster** than `MEDIUM`, beats `FASTEST` (steady-ratio polyphase cache) |
| **`cantrips::resample`** `48 → 44.1 kHz` (blk=128) | **30.9 ns/out frame** (`675× RT`) | `SRC_SINC_MEDIUM` `68.9 ns` · `FASTEST` `34.7 ns` | **2.23× faster** than `MEDIUM`, beats `FASTEST` (steady-ratio polyphase cache) |
| **`cantrips::resample`** `96 → 48 kHz` (blk=128) | **51.6 ns/out frame** (`404× RT`) | `SRC_SINC_MEDIUM` `134.0 ns` · `FASTEST` `50.4 ns` | **2.60× faster** than `MEDIUM`, parity with `FASTEST` (anti-aliased 109-tap cache) |
| **`cantrips::resample`** continuous glide (blk=128) | `94.6 ns/out frame` (`220× RT`) | `SRC_SINC_MEDIUM` `61.0–134.0 ns` | Dynamic per-sample sinc path; no steady-ratio cache while gliding |
| **`cantrips::stretch`** `0.75×` unity pitch (4s stereo) | **141.4 ns/out frame** (`147× RT`) | C++17 WSOLA `567.8 ns` | **4.02× faster** than naive clean-room C++17 WSOLA (with transient preservation) |
| **`cantrips::stretch`** `0.8×`, `+12 st` (4s stereo) | **380.2 ns/out frame** (`55× RT`) | C++17 WSOLA `1,134.2 ns` | **2.98× faster** than clean-room C++17 WSOLA (windowed-sinc pitch stage) |
| **`cantrips`** 6-band biquad EQ (blk=128) | **22.4 ns/frame** (`0.11%` core) | C++17 biquad `27.2 ns` | **1.21× faster** than clean-room C++17 `-O3` |
| **`cantrips`** 8-line FDN reverb (blk=128) | `13.5 ns/frame` (`0.065%` core) | C++17 FDN `6.5 ns` | C++17 baseline omits damping/modulation smoothing; Rust stays under `0.07%` core |
| **`scriptorium-flac`** 16-bit L8 decode (10s stereo) | **4.98 ms** (`2,006× RT`, `367 MB/s`) | Xiph `libFLAC` `5.02 ms` | **Parity** with C `libFLAC` in `#![forbid(unsafe_code)]` Rust (0-LSB bit-exact) |
| **`scriptorium-flac`** encode 16-bit / 24-bit (10s) | `24.41 ms` / `27.74 ms` (`410×`/`361× RT`) | Xiph `libFLAC -5` `10.89 ms` / `12.96 ms` | **2.2× slower** than C `libFLAC` (safe Rust, byte-deterministic; SIMD encode not yet added) |
| **`runecraft-core`** `handoff::ring` 2T xcore (1M) | **11.45 ns/msg** (p99 `12.91 ns`) | C++17 `std::atomic` `13.75 ns` (p99 `24.08 ns`) | **1.20× faster** median, **1.87× tighter** p99 across cores |
| **`runecraft-core`** `MeterSnapshotRing` 2T xcore (1M) | **15.39 ns/msg** (p99 `16.93 ns`) | Unpadded Rust `120.99 ns` (p99 `184.14 ns`) | **7.86× faster** median, **10.9× tighter** p99 after 64-byte cache-line padding |
| **`leyline`** 1,000-node chain (blk=128) | **16.33 µs/blk** (`0.61%` core) | `53.3 µs` (`2%` budget) | **3.3× under** the 2% budget; lock-free, delay-compensated graph |
| **`leyline`** 1,000-node fan-in `999→1` (blk=128) | `58.50 µs/blk` (`2.19%` core) | Flat C++17 sum `8.15 µs` | Dynamic DAG scheduling + delay compensation vs unscheduled flat array sum |
| **`simulacrum-core`** 16-voice `VA uni=1` (blk=128) | `431.1 ns/frame` (`2.07%` core) | Flat C++17 16v `100.4 ns` | Full ZDF SVF + waveshaper + drift/LFO in `#![forbid(unsafe_code)]` Rust (`< 0.05 dB` parity) |
| **`simulacrum-core`** 16-voice `VA uni=4` / `FM uni=4` | `704.1 ns` / `1,109.3 ns` (`3.38%` / `5.32%` core) | — | 64 oscillators + 32 ZDF filters (`VA`), 4-op FM + wavetable (`FM`) on one core |

*Cross-platform note: numbers above are measured on Apple M4 (macOS). Linux x86_64, Windows x64, Android, iOS, and WebAssembly browser throughput vary by compiler and CPU architecture.*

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
