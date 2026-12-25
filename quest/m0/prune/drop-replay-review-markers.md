# [L] Delete Replay, Clips, Markers, and the REVIEW page

## Goal

Replay, instant clip saving, session markers, the `REVIEW` page, the `replay`
source kind, and background per-source replay encoding are completely removed
from `moq-scene` and `moq-studio`.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ delete Replay, Clips,
Markers, the `REVIEW` page, and per-source replay encoders completely
(rejected: keeping a minimal single-program 30s clip button; keeping all).
Holding a background H.264 encode session per live source just to feed a 30s
replay buffer adds 5.2k LOC and complex session-eviction logic for a niche
workflow.

- Delete `rs/moq-scene/src/replay.rs`, `rs/moq-studio/src/replay.rs`,
  `rs/moq-studio/src/past.rs`, `rs/moq-studio/src/markers.rs`,
  `rs/moq-studio/src/shelf.rs`, and `rs/moq-studio/src/ui/review.rs`. Keep
  `rs/moq-scene/src/clip.rs`, which is the layer/filter copy-paste clipboard,
  not replay clips.
- Remove the `replay` source kind from `rs/moq-scene/src/collection.rs`,
  `source.rs`, `compositor.rs`, and `edit.rs`.
- Stop encoding per-source tracks solely to keep a replay past (remaining
  recording uses are removed in
  [Simplify local recording](/quest/m0/prune/simplify-recording-and-source-tracks.md)).
- Remove the dock's Save clip and Drop a marker buttons, Replay/Clip/Marker
  hotkeys and palette entries, `Page::Review`, `Mod::Review`, `mp4-atom` (if
  nothing else in `moq-studio` uses it), `getrandom` (`markers.rs:87` is its
  sole caller in `moq-studio`), `rustix`'s `fs` feature (`shelf.rs:307` is its
  sole caller), and `windows-sys`'s `Win32_Storage_FileSystem` feature
  (`shelf.rs:319` is its sole caller) from `rs/moq-studio/Cargo.toml`.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
