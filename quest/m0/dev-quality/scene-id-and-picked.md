# [M] Add runtime SceneId and migrate UI Picked selection to Id

## Goal

`Scene` carries a runtime `SceneId` alongside `Item::id`, all runtime
compositor/engine/UI/error tables key by `SceneId` and `Id` instead of
scene-name strings and `Vec` indices, and `Picked` tracks `(LayerId, Id)`,
deleting manual runtime rename propagation (`Compositor::rename`, `View::rename`,
`Panels::renamed`) and index-chasing selection code while keeping saved
per-user hotkeys and external scene reloads intact.

Non-goals: persisting `SceneId` or `Item::id` in `show.toml` or saved user
hotkey storage (both keep human-readable scene and source names).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Add runtime `SceneId` on `Scene` AND migrate `Picked` to `(LayerId, Id)`
  in one coherent pass, deleting runtime `Compositor::rename`, `View::rename`,
  `Panels::renamed`, and `shifted_since` index chasing while preserving
  name-keyed saved hotkeys and `Collection::recognize` reload continuity
  (rejected: migrating `Picked` to existing `Item::id` alone, which leaves
  string-keyed runtime scene maps and rename-propagation bugs intact).

Why this matters:

- String-keyed scene maps and index-based selection caused 55 confirmed-fixed
  review findings across 28 PRs (`#16`, `#71`, `#191`, `#194`, `#200`, `#368`)
  and drove 7 review rounds on abandoned PR `#337` (`source-size`).
- [`moq_scene::Item`](/rs/moq-scene/src/collection.rs) already has runtime
  `pub id: Id` (`#213`), but `Scene` (`collection.rs:1179`) has only
  `name: String`, and [`rs/moq-studio/src/ui.rs`](/rs/moq-studio/src/ui.rs)
  still defines `struct Picked { layer: Layer, index: usize }` (`ui.rs:1122`),
  forcing manual index-chasing across reorders, swaps, inserts, and renames.
- `moq-scene` has `publish = false` with `moq-studio` as its sole consumer, so
  internal API changes carry zero downstream breakage.

Implementation steps:

1. **Add `SceneId`, `LayerId`, and reload recognition in `moq-scene` (`rs/moq-scene/src/collection.rs`, `rs/moq-scene/src/edit.rs`, `rs/moq-scene/src/lib.rs`)**:
   - Add `pub struct SceneId(u64)` with `#[serde(skip, default = "SceneId::fresh")]`
     on `Scene::id` (preserving `id` across edits, undo/redo, and renames;
     assigning a fresh ID on duplicate/paste, matching `Item::id`).
   - Add `pub enum LayerId { Scene(SceneId), Top }` alongside `Layer` (with
     lookup helpers on `Collection`: `scene_by_id`, `item_by_id`,
     `index_of_item`) so callers resolve by ID in O(n) over small scene/item
     lists without holding stale indices or names.
   - Extend `Collection::recognize` (`collection.rs:169`, called by
     `State::replace` at `engine.rs:759` on external reload) to carry
     `Scene::id` across reload alongside `Item::id` (matching by scene name
     first, then by shared items, so reloading `show.toml` never takes the
     live program scene off air).
2. **Key runtime state by `SceneId` and keep persisted hotkeys name-backed (`rs/moq-scene/src/compositor.rs`, `rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/hotkeys.rs`)**:
   - Switch compositor program/preview/transition/output/thumbnail keys and
     engine scene references from `String` scene names to `SceneId`.
   - Delete runtime scene-rename remapping in `Compositor::rename`,
     `View::rename`, and `Panels::renamed`.
   - Keep saved per-user hotkey bindings (`Bindings` with
     `Action::Scene(String)` at `controls.rs:31`, persisted at `ui.rs:790` and
     loaded at `ui.rs:763`) keyed by scene name on disk: resolve to `SceneId`
     at runtime, write back using the scene's current `name`, and update
     persisted bindings on rename via `SceneId` (or keep `State::take_renames` /
     `Hotkeys::rename` strictly for updating saved bindings' scene names).
3. **Migrate `Picked` and UI selection to `(LayerId, Id)` (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/build.rs`, `rs/moq-studio/src/ui/layers.rs`, `rs/moq-studio/src/ui/inspector.rs`, `rs/moq-studio/src/ui/shell.rs`)**:
   - Replace `struct Picked { layer: Layer, index: usize }` with
     `struct Picked { layer: LayerId, item: Id }`.
   - Key `Spot::Pad(SceneId)`, pad rename/remove sheets, and off-air scene
     editing by `SceneId`.
   - Delete manual selection index-fixup helpers (`ui.rs:1512`, `ui.rs:1685`,
     `shifted_since` at `ui.rs:2387`).
4. **Tests**:
   - Add unit/compositor tests covering swapping two scenes' names mid-transition
     and while edited off air, external `State::replace` reload keeping the
     program scene's `SceneId` on air, saved hotkey persistence surviving a
     scene rename and reload, reordering/inserting/deleting layers while
     another layer is selected, and undo/redo restoring both `SceneId` and
     `Item::id` selection without losing focus.

Validation: `just ci` and `just render-sw` pass.

## Related

- [A new layer takes its picture's own shape](/quest/m0/ux/source-size.md) - re-implements `#337` cleanly on top of stable `Id` selection
- [Audio is layers](/quest/m0/ux/audio-layers.md) - adds/reorders sound layers without index-selection churn
- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - removes additional string-keyed maps (Multiview, Slots, Published scenes)
