# [M] Add kit egui interaction guardrails and centralized InputOwner

## Goal

[`rs/moq-studio/src/kit/`](/rs/moq-studio/src/kit/widgets.rs) provides
focus-scrolling list rows, a shared `kit::DoubleClick` detector, and a
truncation-safe header-plus-trailing-button helper, and all keyboard dispatch
routes through one frame-level `InputOwner` precedence enum, eliminating
recurring egui scroll, click-counting, overlap, and key-leak bugs by
construction.

Non-goals: re-fixing the two point issues in
[Editor leftovers](/quest/m0/ux/editor-leftovers.md) (`#366` items 2–3),
changing visual styling, or reorganizing `Panels` fields (split into
[Centralize transient UI state behind a generation-reset TransientUi](/quest/m0/dev-quality/transient-ui-reset.md)
so it does not churn fields slated for `quest/m0/prune/`).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Split `kit/` guardrails + `InputOwner` (unblocked now) from `TransientUi`
  extraction (sequenced after UI `prune/` cuts) (rejected: bundling both into
  one quest now, which would touch ~20 `Panels` fields `prune/` deletes).

Why this matters:

- 31 confirmed-fixed review findings across 21 PRs plus post-merge fixes
  `#265`, `#323`, `#355`, `#414`, `#416`, `#418`, and `#366` stemmed from the
  same egui pitfalls: `ScrollArea` not scrolling focused/revealed items into
  sight (3 separate PRs: `#265`, `#355`, `#414`), raw `response.double_clicked()`
  miscounting rapid clicks (`#267` → `#416`, while `mixer.rs:1438`,
  `shell.rs:371`, `ui.rs:2002` still bypass `Clicks`), unconsumed keyboard
  events leaking from browser-source `Interact` into scene pads (`#355`),
  unbounded `caps_galley` headers overlapping fixed buttons (`#366`), and
  missing `ui.push_id` on dynamic rows (`#42`).

Implementation steps:

1. **Promote and add `kit/` primitives (`rs/moq-studio/src/kit/widgets.rs`, `rs/moq-studio/src/ui/clicks.rs`)**:
   - Move `ui/clicks.rs`'s `Clicks` into `kit::DoubleClick` and adopt it across
     all double-click handlers (canvas crop in `ui/build.rs`, slider 0 dB reset
     in `ui/mixer.rs` and `ui/sound.rs`, title-bar maximize in `ui/shell.rs`,
     and `ui.rs:2002`) so no caller relies on raw `response.double_clicked()`.
   - Add `kit::scroll_row(ui, id, ...)` requiring an explicit `Hash` ID for
     `ui.push_id` and automatically calling `response.scroll_to_me(None)` on
     `response.gained_focus()`, and migrate scrollable lists (`ui/mixer.rs`,
     `ui/add.rs`, `ui/palette.rs`, `ui/layers.rs`, `ui/settings.rs`) onto it.
   - Add a `kit::header_with_action` layout helper that allocates the trailing
     button width first and bounds/ellipsizes the title/tab galley to the
     remaining width so long names can never cover trailing action buttons.
2. **Centralize keyboard routing via `InputOwner` (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/build.rs`, `rs/moq-studio/src/ui/shell.rs`, `rs/moq-studio/src/interact.rs`)**:
   - Resolve one `enum InputOwner { Modal, WebInteract, TextEdit, Canvas, Global }`
     once per frame before dispatching keyboard shortcuts (`Escape`, `Delete`,
     `Backspace`, `Space`, `Enter`, arrows, `Ctrl+K`, scene/pad keys).
   - Route every keyboard handler through `InputOwner` (replacing scattered
     `if !self.interact.active()` and `pad_focused` checks) and consume keys
     handled by `WebInteract` / `Modal` / `TextEdit` so lower-precedence
     handlers never observe them.
3. **CPU `egui_kittest` unit tests (`rs/moq-studio/src/kit/widgets.rs`, `rs/moq-studio/src/ui.rs`)**:
   - Test `kit::scroll_row` Tab focus auto-scrolling, `kit::DoubleClick`
     single-then-double and off-rect rejection, `kit::header_with_action`
     keeping trailing buttons clickable under long labels, and `InputOwner`
     blocking Delete/Space/Tab on scene pads while `WebInteract` or a modal is
     active.

Validation: `just ci` passes with the new CPU `egui_kittest` unit tests.

## Related

- [Editor leftovers](/quest/m0/ux/editor-leftovers.md) - addresses `#366` items 2–3 directly; `kit::header_with_action` generalizes item 3's layout guard
- [Centralize transient UI state behind a generation-reset TransientUi](/quest/m0/dev-quality/transient-ui-reset.md) - sibling quest covering stale transient `Panels` state after UI `prune/` lands
