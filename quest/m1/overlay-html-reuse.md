# [S] Reuse unchanged overlay HTML in Compositor::update

## Goal

`Compositor::update` reuses unchanged `Source::Overlay` HTML without per-frame
full-string comparisons or clones, while preserving `Source::Layer`
clock-offset updates. Changing overlay rendering or Blitz is a non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Fix per-frame overlay HTML comparison and cloning in `moq-scene`.

Changes:
- In `rs/moq-scene/src/collection.rs:2352`, `rs/moq-scene/src/source.rs`, and
  `rs/moq-scene/src/compositor.rs:1320-1350`, store `Source::Overlay { html }`
  as `Arc<str>` (enabling serde's `rc` feature for the scene-file type, and
  updating constructors in `rs/moq-studio/src/ui/add.rs` and
  `rs/moq-studio/src/ui/start.rs`) with an `Arc::ptr_eq` fast path in
  `plays_alike` / equality, and skip the unconditional
  `layer.source = source.clone()` on every frame when the layer already exists
  and its `Source` has not changed.
- Measure before and after on a large static overlay (~270 KB HTML) to verify
  both CPU time and per-frame allocations drop, and add a unit test confirming
  `Source::Layer` clock-offset updates still propagate.

## Closes

- [#309](https://github.com/moq-dev/studio/issues/309)
