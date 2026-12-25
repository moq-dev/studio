# [S] Centralize transient UI state behind a generation-reset TransientUi

## Goal

All ephemeral per-show/per-edit UI state on `Panels` (active drags, crop mode,
in-progress renames, pending confirmations, pane notices, and double-click
pairing) lives in a single `TransientUi` struct that resets atomically whenever
the collection generation changes across undo, redo, reload, or show switch,
eliminating stale UI state bugs across edits.

Non-goals: resetting persistent per-user preferences (such as `locked`, `rail`,
hotkeys, or Listen output) or redesigning UI pages.

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Sequence `TransientUi` extraction after the major UI `prune/` cuts
  (`drop-niche-ui-pages`, `drop-replay-review-markers`, `drop-mods-page`) so it
  operates on the lean `Panels` struct instead of churning ~20 fields slated
  for deletion (rejected: extracting `TransientUi` before pruning).

Why this matters:

- 44 confirmed-fixed review findings across 29 PRs plus fixes `#16`, `#42`,
  `#240`, `#262`, `#323`, and `#418` came from individual transient fields on
  `Panels` (`rs/moq-studio/src/ui.rs:990-1120`) being forgotten on undo, redo,
  reload, pane switch, or show switch (e.g., an active rename surviving undo,
  a Settings pane error bleeding onto another pane, or a stale drop fault).

Implementation steps:

1. **Group ephemeral `Panels` fields into `TransientUi` (`rs/moq-studio/src/ui.rs`)**:
   - Move ephemeral interaction/edit fields (`cropping`, `clicks`, `drag`,
     `moving`, `renaming_pad`, `removing_pad`, `renaming_show`, `interacting`,
     `adding`, `dropping`, `palette`, `restart`, `saved`, `faults`, etc.,
     adjusted for what remains after `prune/`) into `struct TransientUi`
     deriving `Default`.
   - Keep persistent/user-preference fields (`locked`, `rail`, `speaker`,
     `snapping`, `hotkeys`, `shows`) outside `TransientUi`.
2. **Bind reset to `collection_generation` (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/ui.rs`)**:
   - Expose a monotonic `generation: u64` on `engine::State` incremented on
     `undo`, `redo`, `reload`, and destructive collection replacement (distinct
     from normal live-editing commits where keeping selection/drag is
     intentional).
   - At the start of each UI frame (and on show switch), when `generation`
     advances, reset `TransientUi` via one explicit `TransientUi::on_reset()`
     method (ending active drags/renames/crop/interact/confirmations atomically
     while preserving any explicit toast message for the reset action itself).
3. **Unit tests**:
   - Add tests proving that `undo`, `redo`, and `reload` atomically clear
     in-progress renames, crop mode, pending delete confirmation, and active
     web interaction without touching persistent user preferences.

Validation: `just ci` passes with the new `TransientUi` reset tests.

## Required

- [Delete Scene Graph, Studio Mode, and Multiview](/quest/m0/prune/drop-niche-ui-pages.md) - removes `graph`, `multiview`, and Studio Mode fields from `Panels`
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes `review` fields from `Panels`
- [Delete the MODS page and move Guest rooms and Both formats into Settings](/quest/m0/prune/drop-mods-page.md) - removes `pictures`/Mods fields from `Panels`

## Related

- [Add kit egui interaction guardrails and centralized InputOwner](/quest/m0/dev-quality/kit-guardrails-and-input-owner.md) - sibling egui guardrail quest
- [Add runtime SceneId and migrate UI Picked selection to Id](/quest/m0/dev-quality/scene-id-and-picked.md) - keeps valid selection stable across normal edits without manual index chasing
