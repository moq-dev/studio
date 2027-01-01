# [S] Fix js/studio fields regressions and fold single-caller micro-modules

## Goal

Fix the interactive control regressions in `js/studio/src/producer/fields.ts`
introduced by `#651`, strip URL credentials in `producer/target.ts` (`#673`
follow-up), and eliminate the single-caller test-induced micro-module
fragmentation added in `#651` while preserving all unit test coverage.

Non-goals: pruning `previewRoute`, `media.test.ts` / `--isolate`, or
`happy-dom` (owned by
[rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md)),
or changing the producer UI's visual design or wire protocol.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- **Fix `js/studio/src/producer/fields.ts` regressions**:
  - `color()` (`fields.ts:229-263`): remove the duplicate `follow()` attached to
    the `opacity` range input (use one `follow()` instance rather than two
    overlapping `input`/`blur` listeners, two `Signal(0)`s, and a no-op
    `write: () => {}` callback).
  - `range()` (`fields.ts:81-112`): fix `waiting` settlement when callers pass
    `write` without `enter`, and route `dblclick` reset (`fields.ts:105-109`)
    through `entered()` so a rejected reset reverts cleanly.
  - `number()` (`fields.ts:150-157`): format the displayed value through the
    same rounded formatter as line 143 so fractional steps do not display
    `"0.30000000000000004"`. For held ArrowUp/ArrowDown repeats (`event.repeat`),
    coalesce under a shared gesture on item/source fields that accept `gesture`,
    and for `patchShow` fields (canvas W/H in `topbar.ts:413-424`, transition
    duration in `scenes.ts:180`, where `ShowPatch` has no `gesture` field)
    update locally during repeats and send once on `keyup`/blur instead of
    spamming separate undo entries.
- **Fold single-caller micro-modules & split grab-bag `pointer.ts`**:
  - Fold `js/studio/src/join/devices.ts` (24 LOC, single caller in
    `join/index.ts:202`) into `join/page.ts` or `join/index.ts` (exporting the
    helper cleanly without triggering `main()` side effects during tests),
    keeping `devices.test.ts` coverage intact (or moving its assertions into
    `page.test.ts`).
  - Fold `js/studio/src/producer/ticket.ts` (36 LOC, single caller in
    `producer/player.ts:34`) into `producer/player.ts`, moving its tests to
    `player.test.ts` / `preview.test.ts`.
  - Split grab-bag `js/studio/src/producer/pointer.ts` (99 LOC mixing unrelated
    Pointer Events stage dragging and HTML5 Drag-and-Drop row reordering) back
    into `stage.ts` (adding unmount/disconnect cleanup for `track()`) and
    `layers.ts`, keeping its test coverage in `stage`/`layers` tests.
  - Keep `js/studio/src/storage.ts` (4 importers) and `js/studio/src/join/feed.ts`
    (shared by `join/index.ts` and `producer/host.ts`).
- **Strip URL userinfo in `js/studio/src/producer/target.ts`**:
  - Clear `url.username = ""` and `url.password = ""` in both `mixer()`
    (`target.ts:16-26`) and `addressed()`'s self-served `new URL("./", page)`
    branch so credentials in a pasted or page URL cannot cause browser
    `fetch()` `TypeError`s or be persisted to session storage.
- **Verification**: Add regression tests in `fields.test.ts` (single listener
  count / rejection revert on `color()` opacity and `range()` `dblclick`,
  rounded value and repeat coalescing / key-release commit on `number()` arrows)
  and `target.test.ts` (userinfo stripped for both `mixer()` and a self-served
  page URL with userinfo and only `#token=`). Run `just ci` (`_check-js` +
  `_test-js`).

## Related

- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - sibling JS test pruning (`previewRoute`, `media.test.ts`/`--isolate`, `happy-dom`)
