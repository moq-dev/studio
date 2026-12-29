# [M] Fix moq-scene invariant bugs, make Text readable, and eliminate per-edit GPU thrashing

## Goal

Build on `#603`, `#611`, and `#612` so `rs/moq-scene` is a sound, clean,
UI-free scene library ready for long-term reuse: fix the verified
panic/invariant bugs in `Crop` and `Item::resize`, remove panicking `From`/`new`
footguns and duplicate `Raw*` serde enums, add `Text` getters and infallible
style setters, finish the `FrameTexture`/`Mixer` pairings, and stop non-visual
edits (such as 25 Hz audio slider drags) from thrashing `Compositor` GPU caches.

Non-goals: encapsulating `Item` or `Scene` fields behind setters, committing
`FilterKind` or `TransitionKind` as public enum variants before a second
consumer needs them, removing `Collection::validate()` or
`Compositor::generation()`, or rewriting `engine/edit.rs`'s `LayerId -> Layer`
call sites beyond fixing `Draft`'s internal duplicate-name bug.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`, prioritizing
compounding long-term library quality over pruning for its own sake):

- **Keep and harden `Crop::then` / `Crop::covering`:** ✅ fix their `f32`
  rounding/invariant bugs rather than deleting them (rejected: deleting them
  solely because `#598` removed their current `moq-studio` caller — aspect-ratio
  cover fitting and closed crop composition are reusable primitives for
  `moq-scene` embedders and future client stages).
- **Make `Text` readable while keeping `FilterKind`/`TransitionKind` internal:**
  ✅ add `Text` getters (`text()`, `size()`, `color()`, `background()`,
  `padding()`, `radius()`), infallible style setters (`set_color`,
  `set_background`, `set_radius`), and `Transition::is_fade()` (matching
  `is_slide()`/`is_wipe()`), while keeping `FilterKind` and `TransitionKind`
  `pub(crate)` until an external Rust consumer needs variant matching
  (rejected: exposing internal `FilterKind`/`TransitionKind` enums speculatively
  before a consumer exists; keeping `Text` write-only).
- **Remove only unsound or misleading APIs:** ✅ remove panicking
  `AssetPath::From<&str>`/`From<String>` and panicking `Text::new`, dead
  `Transition::checked`/`Filter::checked` (false docs referencing non-existent
  public variants), pass-through `Collection::filters`/`Collection::crop`
  (stale `Collection::video` leftovers that ignore `self`), copy-pasted
  `RawTransition`/`RawFilter` enums, and unused `pollster = "1"` from
  `rs/moq-scene/Cargo.toml` (rejected: pruning harmless tested getters like
  `Compositor::generation()`).

Implementation steps:

1. **Fix `#603` invariants, deduplicate serde wrappers, and expose read-only inspection (`rs/moq-scene/src/collection.rs`, `text.rs`, `Cargo.toml`)**:
   - Fix `Crop::then` (`collection.rs:1618-1628`) to compute in `f64` and clamp
     the resulting edges strictly below `1.0` (`left + right < 1.0`,
     `top + bottom < 1.0`) instead of panicking via `.expect(...)` under `f32`
     rounding.
   - Fix `Crop::covering` (`collection.rs:1633-1652`) to clamp `trim` strictly
     below `0.5` (and validate via `Crop::new` / invariant check) so extreme
     finite aspect ratios cannot construct `left + right == 1.0`.
   - Guard `Item::resize` (`collection.rs:1111-1123`) so scaling cannot overflow
     `rect.width` or `rect.height` to `f32::INFINITY`.
   - Remove panicking `From<&str>` / `From<String>` on `AssetPath`
     (`rs/moq-scene/src/collection.rs:103-113`), matching `BroadcastPath`'s `FromStr` / `TryFrom`
     (update test call sites to `.parse().unwrap()`).
   - Unify `Text` construction on fallible `Text::new(...) -> Result<Self, Error>`
     (dropping the panicking `new` / `try_new` split), add public getters
     (`text()`, `size()`, `color()`, `background()`, `padding()`, `radius()`),
     and make `set_color`, `set_background`, and `set_radius` infallible direct
     field writes without cloning `Text` or re-running `self.layout()`.
   - Derive `Deserialize` on `pub(crate)` `FilterKind` and `TransitionKind`
     and use `#[serde(try_from = "FilterKind")]` /
     `#[serde(try_from = "TransitionKind")]` to delete the copy-pasted
     `RawFilter` and `RawTransition` enums, and add `Transition::is_fade()` to
     match `is_slide()` and `is_wipe()`.
   - Delete dead `Transition::checked` (`collection.rs:791`), `Filter::checked`
     (`collection.rs:1495`), dead `skip_serializing_if` attributes on
     `Deserialize`-only `RawShape`/`RawAudio`/`RawText`, dead `Source::validate`
     no-op (`collection.rs:1943`), misleading pass-through `Collection::filters`
     / `Collection::crop` (`collection.rs:346-353`), and strictly redundant
     leaf re-checks in `Graph::validate` (`canvas.validate`,
     `transition.validate`, `item.rect.validate`, `item.shape.validate`,
     `item.crop.validate`, `validate_filters`, `unnamed`/`is_absolute`
     `AssetPath` checks, and `audio.validate`). **Keep** the blank/control-
     character scene-name (`collection.rs:455`) and source-name
     (`collection.rs:500-509`) checks, since names are plain `String` keys.
   - Stop double-prefixing `Collection::from_toml` leaf errors
     (`"scene file: invalid scene collection: ..."`) by returning plain reason
     strings from `TryFrom` impls.
   - Remove unused production dependency `pollster = "1"` from
     `rs/moq-scene/Cargo.toml:30`.
2. **Fix `#612` GPU thrashing and `Draft` bugs (`rs/moq-scene/src/collection.rs`, `edit.rs`, `compositor.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Guard `self.render.compositor.fit(&next)?` in `Program::adopt_collection`
     (`rs/moq-studio/src/engine.rs:2032`) on `resized`, and make
     `Compositor::fit` a no-op preserving `transient`, `generation`, and
     `prepared` when `program == self.view.program.canvas` (updating only
     framerate if size matches).
   - Track a separate `visual_version` on `Collection` (advanced only when
     canvas, transition, scenes, top items, or visual sources change—not on
     `[audio]` edits) so `Compositor::render` (`compositor.rs:578-582`) does not
     clear `prepared` blur/shadow rasters, force full GPU re-composites, or
     flush export/JPEG caches during 25 Hz audio slider drags.
   - Sync `canvas.framerate` in `Compositor::render` (`compositor.rs:575-577`)
     so thumbnail redraw periods never go stale after a framerate-only edit.
   - Fix `Draft::remove_source` (`rs/moq-scene/src/edit.rs:592-606`) and `Draft::set_text`
     (`rs/moq-scene/src/edit.rs:558-575`) to iterate and mutate by `LayerId` instead of
     round-tripping through scene name `&Layer`, fixing wrong-scene edits when
     two scenes temporarily share a name mid-draft.
   - Preserve `Collection::version` (and `visual_version`) in `Draft::into_parts`
     (`rs/moq-scene/src/edit.rs:789`) when `self.edit.changes.is_empty()` or all changes are no-ops.
3. **Finish `#611` pairings (`rs/moq-scene/src/scale.rs`, `source.rs`, `compositor.rs`, `rs/moq-studio/src/engine/export.rs`, `feed.rs`, `engine.rs`)**:
   - Rename `FrameTexture::as_ref` (`scale.rs:114`) to `frame(&self) -> FrameRef<'_>`
     to eliminate the `Arc::as_ref` UFCS collision in `engine/export.rs`.
   - Expose `Compositor::thumbnail_frame(&self, &Thumbnail) -> Option<FrameRef<'_>>`
     (coordinating with `same-origin-moq-preview`'s `Compositor::preview_frame()`).
   - Store `start: Instant` inside `source::Mixer` so
     `Mixer::advance_to(&mut self, now: Instant)` cannot drift from
     `AudioBus::mixed().start()`, and read `sources.context().audio.config()` in
     `rs/moq-studio/src/feed.rs:141` instead of hardcoding `Config::default()`.

Validation: unit tests for `Crop::then` extreme `f32` rounding, `Crop::covering` extreme aspect ratios, `Item::resize` overflow guard, `Text` getters and infallible style setters, `Transition::is_fade()`, blank/control-character source-name rejection staying enforced, clean single-prefixed `from_toml` errors, mid-draft duplicate-scene-name `remove_source`/`set_text`, no-op `Draft::into_parts` version stability, audio-only edits keeping `Compositor` `prepared`/revision stable, and `Mixer::advance_to(now)`; `just ci` and `just render-sw` pass.

## Related

- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - also adds `Compositor::preview_frame()` on `Compositor`
