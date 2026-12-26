# [L] Trim visual FX, keyframes, advanced transitions, clones, and program sources

## Goal

`moq-scene` and `moq-studio` keep only the core visual FX and scene primitives
most streamers use: crop, layer shape (square, rounded, circle, arch, border,
and drop shadow), opacity, basic color adjustments (`brightness`, `contrast`,
`saturate`, `grayscale`, `sepia`, `hue_rotate`, `invert`), `blur`,
`chroma_key`, and `cut`/`fade`/`slide`/`wipe` transitions. 3D `.cube` LUTs,
source masks, 15 CSS blend modes, `luma_key`, per-layer keyframes, Move and
Stinger transitions, `clone` sources (Linked layers), and `program` scene
sources are completely removed.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ trim visual FX and scene
model to essentials and delete LUTs, masks, 15 blend modes, `luma_key`,
keyframes, Move and Stinger transitions, clones/Linked layers, and `program`
scene sources (rejected: keeping Move/Stinger transitions; keeping all).
Clones (645 core mentions), keyframes (171 mentions), and Stinger/Move
transitions (99 mentions) heavily inflate `compositor.rs`, `engine.rs`,
`collection.rs`, `edit.rs`, and `effect.wgsl`.

- Delete `rs/moq-scene/src/lut.rs` and `.cube` drag-and-drop handling in
  `rs/moq-studio/src/ui/drop.rs`.
- Remove `Source::Lut`, `Source::Clone`, `Source::Program`, layer `blend`,
  layer `keyframes`, `Filter::Lut`, `Filter::Mask`, `Filter::LumaKey`,
  `Transition::Move`, and `Transition::Stinger` from `collection.rs`, `edit.rs`,
  `compositor.rs`, `effect.rs`, `effect.wgsl`, and `engine.rs`.
- Keep `Source::Scene` (nested scenes) if still clean without `Source::Program`,
  and keep shared sources across layers without the `clone` / **Make
  independent** / **Duplicate as its own copy** / `Mod::Linked` UI.
- Remove the inspector's **Animate** tab, blend-mode picker, LUT/mask filter
  controls, and `Mod::Linked`.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests (mark breaking
  scene-file removals with `!` in the PR title).

## Waiting

- Maintainer: choose an implementation split before this quest is resumed
  - Keep the full trim in this PR (Recommended) - update `moq-scene`'s model, compositor, effect pipeline, editor, and studio consumers together, then run the gated checks
  - Split the trim into independent model, compositor, and studio PRs - reduces per-PR compile surface but changes the parallel-quest merge plan and requires coordination
