# [S] Delete CPU background removal, Capture Gone Dark, and rune-fx shaders

## Goal

CPU `tract-onnx` background removal (plus its 8 `tract-*` crates and bundled
ONNX model), Capture Gone Dark GPU tile readbacks, and `rune-fx` UI shader
effects (plus its OS reduced-motion listeners) are completely removed. Stalled
captures still report via the free timestamp-based stalled check, and the UI
uses plain flat egui styling.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan):
- ✅ Delete CPU `tract-onnx` background removal, its 8 `tract-*` crates, and
  bundled 452 KB ONNX model (rejected: keeping it).
- ✅ Delete Capture Gone Dark GPU readbacks and keep only the timestamp-based
  stalled check (rejected: keeping GPU readbacks).
- ✅ Delete `rune-fx` UI shader effects and OS reduced-motion listeners, using
  flat egui styling (rejected: keeping `rune-fx`).

Details:
- Delete `rs/moq-scene/src/matte.rs`, `rs/moq-scene/src/matte.wgsl`, and
  `rs/moq-scene/src/model/` (`selfie_segmentation_landscape.onnx`, `README.md`).
  Remove `tract-onnx` from `rs/moq-scene/Cargo.toml`, the `[profile.dev.package.tract-*]`
  overrides from root `Cargo.toml`, `background = "remove"` from `collection.rs`,
  and the Remove background toggle from the inspector.
- Delete `rs/moq-scene/src/dark.rs` and `rs/moq-scene/src/dark.wgsl`, plus
  `expect_dark` from `collection.rs` and all gone-dark logic from
  `rs/moq-studio/src/ui/dark.rs`. Keep the stalled-picture badge, popover fixes
  ("Open it again"), and stalled health count from `ui/dark.rs` (renaming it
  to `ui/stalled.rs` or folding it into `ui/layers.rs`).
- Delete `rs/moq-studio/src/fx.rs` and `rs/moq-studio/src/fx/motion.rs`, remove
  `rune-fx` from root and `rs/moq-studio/Cargo.toml`, remove `ashpd`'s
  `settings` feature and `objc2-app-kit`'s `NSWorkspace` feature if unused, and
  draw tally borders, pulsing dots, and keycaps with plain egui painters.
- Update `README.md`, `justfile` (`render-sw`'s `dark::tests::` filter),
  `rs/moq-studio/src/shots.rs`, and tests.
