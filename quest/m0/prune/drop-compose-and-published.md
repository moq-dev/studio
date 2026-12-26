# [L] Delete viewer-side composition, --watch, and Published scenes

## Goal

Viewer-side composition, `moq-studio --watch`, independently published sources,
and published scenes (separate scene broadcasts, custom per-scene canvas sizes,
and per-scene virtual cameras) are completely removed from `moq-scene`,
`moq-studio`, and `moq-studio-camera`. The studio publishes only the program (in the show's chosen orientation,
landscape or portrait, plus portrait renditions alongside landscape when Both
formats is enabled) and exposes a single program virtual camera.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ delete viewer-side
composition, `--watch`, Published independently, and Published scenes
(rejected: keeping Published scenes alone; keeping all). No customer asks for
viewer-side composition, and published scenes/sources heavily entangle
`compositor.rs`, `engine.rs`, `collection.rs`, `publish.rs`, and `vcam.rs`
while burning GPU encode sessions.

- Delete `rs/moq-scene/src/composition.rs` and `rs/moq-studio/src/watch.rs`,
  plus the `--watch` CLI flag and its path in `rs/moq-studio/src/main.rs`.
  Keep `rs/moq-scene/src/playout.rs`, which broadcast sources (guests) still
  use. Remove `moq-json` from `rs/moq-scene/Cargo.toml` (`composition.rs` is
  its sole caller there) and move `hang`'s `async` feature in
  `rs/moq-studio/Cargo.toml` to `[dev-dependencies]` (`watch.rs` is its sole
  non-test caller; drop `moq-json`'s `async` feature in `moq-studio` too once
  `remote.rs` and `health.rs` echo are gone).
- Remove `[published.<source>]`, scene `published = true`, scene `size`, and
  scene `audio` fields from `rs/moq-scene/src/collection.rs`, `edit.rs`,
  `compositor.rs`, and `publish.rs`. Reject removed fields cleanly on load or
  document the breaking format change with `!` in the PR title.
- Remove per-scene virtual camera toggles and creation from
  `rs/moq-studio/src/vcam.rs`, `vcam/pipewire.rs`, `rs/moq-studio-v4l2`,
  `vcam/macos.rs`, and `rs/moq-studio-camera/src/extension.rs` (program virtual
  camera only).
- Remove Published scenes UI from Settings > Show (Scene sizes), Settings >
  Destinations, Studio inspector, and `Mod::Published` (until the `MODS` page
  itself is removed).
- Update `README.md`, `justfile` (`render-sw`'s `watch::tests::` filter),
  `rs/moq-studio/src/shots.rs`, and unit/integration tests.
