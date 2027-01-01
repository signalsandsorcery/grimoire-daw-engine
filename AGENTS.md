# Notes for agents and contributors

The headless engine prototype that puts the components together, with a JSON-RPC layer and a browser prototype.

Read [README.md](README.md) first: it says what exists today and what is planned. Do not use or document a planned API.

## Rules

- **No interface needed.** Everything the engine does can be reached by a method.
- **The other components are pinned.** Each is a git dependency with its commit, in [Cargo.toml](Cargo.toml) and [the sampler's Cargo.toml](crates/grimoire-web/sampler/Cargo.toml). Move a commit only in the pull request that needs the newer code.
- **The audio callback never allocates, frees, locks, waits or makes a system call.** Build what it needs beforehand and hand it over.
- **A change comes with the test that fails without it.**

## Before you push

```sh
cargo fmt --check
(cd crates/grimoire-web/sampler && cargo fmt --check)
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked --no-fail-fast
```

These are the commands of [the CI workflow](.github/workflows/ci.yml). `rust-toolchain.toml` pins the Rust version, and `rustup` installs it on first use.

To try a change of another component before it is pushed, add a `[patch."https://github.com/signalsandsorcery/<repository>"]` section with its path to Cargo.toml, and do not commit that. The web part, with the target `wasm32-unknown-unknown` installed:

```sh
cargo build --locked --target wasm32-unknown-unknown -p grimoire-web -p familiar-gain-wasm
node --test crates/grimoire-web/web/instrument-slot.test.mjs crates/grimoire-web/web/instrument-host.test.mjs crates/grimoire-web/web/instrument-presets.test.mjs
```

`crates/grimoire-web/sampler` is a workspace of its own, with its own lockfile.
