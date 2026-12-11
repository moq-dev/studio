# [M] Delete Scene Graph, Studio Mode, and Multiview

## Goal

The `GRAPH` page (Scene Graph), Studio Mode (Cue, TAKE, AUTO), and the
Multiview second-monitor window are completely removed from `moq-studio`.
Editing a scene off air stays available through **Edit off air** on a scene
pad's menu.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan):
- ✅ Delete Scene Graph (`ui/graph.rs`, 1.0k LOC) (rejected: keeping it).
- ✅ Delete Studio Mode (`ui/cue.rs`, 475 LOC), keeping direct scene switching
  plus Edit off air (rejected: keeping Studio Mode).
- ✅ Delete Multiview (`ui/multiview.rs`, 950 LOC) (rejected: keeping it).

Details:
- Delete `rs/moq-studio/src/ui/graph.rs` and `rs/moq-studio/src/ui/multiview.rs`.
- Remove Studio Mode (`Cue`, `TAKE`, `AUTO`, and the NEXT card) from
  `rs/moq-studio/src/ui/cue.rs`, keeping `off_air_header` (used by Edit off
  air in `ui/build.rs`) and `transition_words` (used in `ui/shell.rs`) by
  renaming or moving them into `ui/build.rs` or `ui/live.rs`.
- Remove `Page::Graph`, `Mod::Graph`, `Mod::Studio`, `Mod::Multiview`,
  Studio Mode / TAKE / AUTO hotkeys and palette entries, Multiview menu item
  and persisted window placement, and the `jiff` dependency from
  `rs/moq-studio/Cargo.toml` (`multiview.rs` is its only caller).
- Clean up cued-scene state in `engine.rs`, `compositor.rs`, and `ui/live.rs`
  while keeping **Edit off air** intact.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
