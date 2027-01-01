# Changelog

Changes to `grimoire-core`, the crate published from this repository. It is before 1.0: a minor release may change the public API.

## Unreleased

### Added

- `GrimoireCore::render_stereo_block` fills a left and a right buffer. Both get the same signal.
- `GrimoireCore::sample_rate`.
- `PluginFormat::Clap`.

### Changed

- The sample rate is held between 4,000 and 768,000 Hz. It was at least 8,000, without an upper limit.
- `tx_status` knows the last 1,024 commits that have ended. Before, every one was kept, so memory grew for as long as a
  program ran. An older one gives `None`.

## 0.2.0 (2026-12-24)

### Added

- `scenes`: `Scene` and `launch`, which selects exactly one scene and returns its members. An unknown id is refused and the previous selection stays.
- `transport`: `ClipTransport`, which plays a looping MIDI clip on the absolute audio-frame clock. Every onset and end is rounded from the same origin, so a loop does not drift, and nothing is allocated while rendering. With it come `Gate`, one note with both ends on that clock, and `clip_loop_beats`, which recovers a loop's length from a recorded clip.

## 0.1.0 (2026-12-20)

First release: typed commands and events, bounded cooperative work, two-step storage commits, and block rendering, with no threads or I/O of its own.
