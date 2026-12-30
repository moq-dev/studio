# [S] Decompose rs/moq-studio/src/engine.rs into cohesive submodules

## Goal

Split the 2,845-line `rs/moq-studio/src/engine.rs` monolith into cohesive
internal submodules so `m1` export pipeline work and future mixer features do
not keep bolting onto one catch-all file.

Non-goals: changing runtime audio/video behavior, `LiveController` semantics,
or splitting `rs/moq-scene` for `wasm32` (deferred until post-`m0` client-side
WebGPU stage rendering).

## Plan

Decided 2026-12-29 and sequenced into `m1` on 2026-12-30 with the maintainer
(`/quest-plan`):

- **Sequence structural split after `m0` engine fixes:** ✅ move the `engine.rs`
  file split into `m1` (splitting the tiny `routing.ts`/`JOIN_PAGE` shim
  pruning into `m0`'s
  [docs-and-license-notice-accuracy](/quest/m0/docs-and-license-notice-accuracy.md))
  so splitting `engine.rs` does not create 6-way merge conflicts with `#614`
  and `m0`'s engine bug-fix quests (rejected: splitting `engine.rs` in parallel
  during `m0`).

Implementation steps:

1. **Keep `rs/moq-studio/src/engine.rs` focused on the public handle surface**:
   - Retain `Engine`, `Gpu`, `Launch`, `Command`, `CommandResult`, and public
     snapshot types in `rs/moq-studio/src/engine.rs`.
2. **Extract cohesive internal submodules under `rs/moq-studio/src/engine/`**:
   - Alongside existing `canvas.rs`, `edit.rs`, `export.rs`, `guests.rs`,
     `live.rs`, `outputs.rs`, and `thumbnails.rs`, separate the program actor
     loop, GPU render/readback cache, audio bus/encoder lifecycle, and unit
     tests into dedicated submodules (`engine/program.rs`, `engine/render.rs`,
     `engine/readback.rs`, `engine/audio.rs`, `engine/test.rs` or equivalent
     clean split) with zero behavioral changes.

Validation: `just ci` and `just render-sw` pass with zero behavioral diffs.

## Related

- [live-controller-and-export-fixes](/quest/m0/live-controller-and-export-fixes.md) - settles `ReadCache` and `LiveController` wiring in `engine.rs` before the split
- [audio-starvation-and-room-flake](/quest/m0/audio-starvation-and-room-flake.md) - isolates `source_tasks` and audio clock inside `engine.rs` before the split
- [state-revision-and-ui-reactivity](/quest/m0/state-revision-and-ui-reactivity.md) - decouples `OpsState` watch publishing inside `engine.rs` before the split
- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - benefits from a modular render/export split in `m1`
