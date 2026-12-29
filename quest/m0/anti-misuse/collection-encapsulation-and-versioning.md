# [M] Encapsulate Collection mutations and replace Compositor::set_layout_revision with automatic versioning

## Goal

Make cross-field `Collection` invariant violations (dangling source
references, cyclic scene nesting, audio settings on non-audio sources,
duplicate scene names, and duplicate `SceneId`/`Id` entries) unrepresentable
in memory, and eliminate silent stale-frame cache corruption in `Compositor`
by replacing manual `Compositor::set_layout_revision(u64)` with an automatic
globally-unique version stamp on `Collection`.

Non-goals: validating individual leaf value types like `Canvas` or
`BroadcastPath` (owned by
[scene-validated-value-types](/quest/m0/anti-misuse/scene-validated-value-types.md)),
redesigning `Change` / `History` to be ID-addressed (owned by
[state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md)), or
changing `Compositor`'s GPU submission pipeline (owned by
[m1/perf](/quest/m1/perf/README.md)).

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **Direct `Collection` field mutation breaks invariants**:
  `rs/moq-scene/src/collection.rs:24-50` exposes every field of `Collection`
  as `pub`. Any caller can remove a referenced source, insert a scene nesting
  cycle, attach `[audio.NAME]` to a still image, or push a cloned `Item` with
  a duplicate `Id`—corrupting `Compositor`'s `PreparedKey` cache
  (`compositor.rs:22-28`) or panicking `Sources::sync`.
- **Silent stale-frame corruption via `set_layout_revision`**:
  `Compositor::set_layout_revision(u64)` (`rs/moq-scene/src/compositor.rs:391-393, 579-592`)
  permanently disables `Collection` diffing once called. Any caller that
  mutates `Collection` and forgets to bump `set_layout_revision`—or passes two
  distinct collections with the same revision—silently renders stale cached
  frames forever. Callers that never call `set_layout_revision` instead pay a
  full `Collection::clone()` and deep equality comparison.
- **Dangling `SceneId` when `retain` is forgotten**:
  `Compositor::retain(&collection)` (`compositor.rs:511-547`) must be called
  manually after deleting a scene, or `program_scene()`, `off_air()`, and
  in-flight transitions keep referring to the removed `SceneId`.

Decided 2026-12-28 (afk, /quest-afk):

- **Private `Collection` fields, `Draft`/`apply`-only mutation (breaking):** ✅
  make `Collection`'s fields private with read-only accessors (`canvas()`,
  `transition()`, `sources()`, `audio()`, `scenes()`, `top()`), funneling all
  mutations through `Draft` / `Collection::apply` (plus `Collection::new`,
  `Collection::from_toml`, and validated `Deserialize`), so every `Collection`
  instance in memory is always valid (`to_toml` can only fail with
  `Error::Format`, never `Error::Invalid`) (rejected: introducing a separate
  `ValidatedCollection` wrapper that duplicates every consumer signature;
  keeping `pub` fields and relying on `validate()`).
- **Automatic globally-unique `Collection` version & delete `set_layout_revision` (breaking):**
  ✅ store a private `version: u64` on `Collection` minted from a monotonic
  `AtomicU64::fetch_add(1, Ordering::Relaxed)` on `new`, `from_toml`,
  `Deserialize`, and every non-empty `Collection::apply` (ignored by
  `PartialEq`, so content equality and TOML round-trips are unchanged);
  delete `Compositor::set_layout_revision`, `layout_snapshot`,
  `layout_revision`, and `last_layout_revision`, checking
  `self.last_collection_version != Some(collection.version())` in O(1) inside
  `Compositor::render` with zero cloning; auto-run `retain` inside
  `Compositor::render` whenever `collection.version()` advances while keeping
  `Compositor::retain` public for immediate pre-render state queries (rejected:
  keeping caller-driven `set_layout_revision(u64)` or per-collection counters
  that can collide across two collections passed to one `Compositor`).

Implementation steps:

1. **Encapsulate `Collection` and add monotonic `version` (`rs/moq-scene/src/collection.rs`, `edit.rs`)**:
   - Make `Collection`'s fields private (`canvas`, `transition`, `sources`,
     `audio`, `scenes`, `top`) and add read-only accessors returning `Canvas`,
     `&Transition`, `&BTreeMap<String, Source>`, `&BTreeMap<String, Audio>`,
     `&[Scene]`, and `&[Item]`.
   - Add a private `version: u64` field initialized via
     `Collection::next_version()` (`AtomicU64`), preserved on `Clone`, ignored
     by `PartialEq` (manual impl listing every content field, matching `Scene`
     and `Item`), and bumped both inside `Collection::apply` (whenever
     `!edit.changes.is_empty()`) and inside `Draft::change` (so any snapshot
     cloned via `Draft::collection()` also gets a fresh version). Expose
     `pub(crate) fn version(&self) -> u64`.
   - Ensure `Deserialize` for `Collection` runs `validate()` (via `try_from`
     raw table or custom `Deserialize`) so deserializing JSON/TOML can never
     yield an unvalidated `Collection`.
   - Keep `Collection::draft` / `Draft` ergonomic for programmatic and test
     construction (adding concise `Draft` helpers where needed so tests build
     valid collections cleanly without raw field mutation).
2. **Simplify `Compositor` layout invalidation (`rs/moq-scene/src/compositor.rs`)**:
   - Delete `Compositor::set_layout_revision`, `layout_revision`,
     `last_layout_revision`, `layout_snapshot`, and the test-only
     `layout_clones` counter.
   - Replace with `last_collection_version: Option<u64>`. In
     `Compositor::render`, when
     `self.last_collection_version != Some(collection.version())`, advance
     `layout_gen`, `generation`, clear `prepared`, call `self.retain(collection)`
     to drop any deleted `SceneId`, and update `last_collection_version`.
   - Delete `self.compositor.set_layout_revision(self.revision)` from
     `rs/moq-studio/src/engine.rs:2310`.
3. **Migrate call sites and tests (`rs/moq-scene`, `rs/moq-studio`)**:
   - Update read sites across `rs/moq-scene` and `rs/moq-studio` to use
     `Collection` getters (note: landing after `delete-desktop-deadwood`
     eliminates `Collection::video`, `clip.rs`, and `file.rs` first).
   - Update direct mutations in `rs/moq-studio/src/guests.rs` (`Room::stage`),
     `rs/moq-studio/src/engine/guests.rs` (`without_guest`, constructing its
     result via `Collection::apply` rather than cloning `draft.collection()`),
     and test fixtures in `moq-scene` / `moq-studio` to mutate via `Draft` +
     `apply`. If `state-telemetry-and-id-edits` has not yet landed to delete
     `align_history_audio` and `restore_history_audio`
     (`rs/moq-studio/src/engine.rs:1016-1078`), rewrite both helpers to apply
     their audio updates via `Draft` + `Collection::apply` rather than adding
     a mutable accessor to `Collection`.
   - Add tests verifying: unmutated clones hit `Compositor`'s layout cache
     with zero invalidation; any edit (or a distinct `Collection` passed to
     the same `Compositor`) invalidates automatically without calling any
     revision setter; deleting a scene and calling `render` without `retain`
     clears stale `program_scene`/`off_air` IDs; and `Collection::deserialize`
     rejects invalid graphs.

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - deletes `Collection::video`, `clip.rs`, and `file.rs`, reducing field-access migration sites
- [state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md) - moves actor mutations to ID-addressed `Draft`/`Change`
- [scene-validated-value-types](/quest/m0/anti-misuse/scene-validated-value-types.md) - validates leaf value types stored inside `Collection`
