# [S] Replace dead Studio Mode preview split in Compositor with explicit off-air stage state

## Goal

`moq_scene::Compositor` models program vs off-air editing directly with an
explicit `off_air: Option<SceneId>` stage state and direct `cut(scene, ...)` /
`transition(scene, ...)` calls, deleting the leftover Studio Mode
`preview_scene` / `set_previewing` / `preview_off_air` synchronization and the
save-mutate-rollback dances in `State::take` and `State::panic` while keeping
`rs/moq-scene` strictly UI-free.

Non-goals: re-introducing Studio Mode, redesigning `Compositor` texture
ownership into `OutputRing` (owned by
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)),
or reworking headphone monitoring / audio routing (owned by
[Audio is layers](/quest/m0/ux/audio-layers.md)).

## Plan

Decided 2026-12-26 (structural simplification audit):

- ✅ Replace `Compositor::preview_scene` + `previewing` with `off_air: Option<SceneId>`
  and direct `cut(scene, ...)` / `transition(scene, ...)` methods (rejected:
  keeping a Preview/Program split after PR `#445` deleted Studio Mode, or
  bundling `mix::Monitor` cleanup that `Audio is layers` already rewrites).

Why this matters (verified in code):

- Studio Mode (independent Preview/Program workflow) was already removed in
  PR `#445`, yet `Compositor` (`rs/moq-scene/src/compositor.rs:101-115, 551, 661-860`)
  and `Engine::State` (`rs/moq-studio/src/engine.rs:320-600`) still maintain
  separate `preview_scene: Option<...>` and `previewing: bool` state:
  - `State::off_air()` (`engine.rs:470-473`) infers whether the operator is
    editing off air by comparing `preview_scene != program_scene`.
  - Five separate state methods (`adopt`, `cut`, `transition`, `open_off_air`,
    `back_to_live` at `engine.rs:336, 424, 440, 485, 529`) must manually call
    `self.preview_off_air()` (`compositor.set_previewing(self.off_air().is_some())`).
  - Because `Compositor::cut()` and `Compositor::transition()` only take
    whatever happens to be in `preview_scene`, `State::take()` (`engine.rs:451-466`)
    and `State::panic()` (`engine.rs:582-590`) save `previewed`, mutate
    `compositor.set_preview(Some(target))`, invoke `transition()`/`cut()`, and
    manually roll `preview_scene` back on error.

Implementation steps:

1. **Replace `Compositor` preview/program split with explicit off-air state and direct takes (`rs/moq-scene/src/compositor.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Replace `preview_scene: Option<SceneId>` and `previewing: bool` on
     `Compositor` with a single `off_air: Option<SceneId>` (enforcing the
     invariant `off_air != program_scene` inside `set_off_air`, `cut`,
     `transition`, and `retain`, and rendering the off-air target whenever
     `off_air.is_some()`).
   - Change `Compositor::cut` and `Compositor::transition` (and `State::cut` /
     `State::transition`) to accept the target scene (`Option<SceneId>`)
     directly instead of reading `preview_scene`, clearing `off_air`
     automatically when a take succeeds (and leaving `off_air` untouched on
     error with zero save/restore boilerplate).
   - Delete `Compositor::set_preview`, `Compositor::set_previewing`,
     `Compositor::preview_scene`, `State::preview_off_air`, and the
     save/restore preview workarounds in `State::take` and `State::panic`, plus
     any remaining `preview_start`/`preview_shown` timeline fields left over
     from keyframes.
   - Keep `rs/moq-scene` strictly UI-free.
2. **Tests**:
   - Update compositor and engine tests for direct `cut`/`transition` and
     `set_off_air`, adding tests verifying failed `take`/`panic` calls leave
     `off_air` unchanged and taking the off-air scene clears `off_air` and
     stops rendering the off-air target.

Validation: `just ci` and `just render-sw` pass.

## Required

- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - removes keyframe timelines (`preview_start`/`preview_shown`) and Stinger transitions from `compositor.rs`
- [Add runtime SceneId and migrate UI Picked selection to Id](/quest/m0/dev-quality/scene-id-and-picked.md) - moves `Compositor` scene references to `SceneId` before changing its stage and take API

## Related

- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - builds on the simplified `Compositor` off-air stage model
