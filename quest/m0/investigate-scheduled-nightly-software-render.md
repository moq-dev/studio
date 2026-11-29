# [M] Investigate scheduled Nightly / Software render and scheduled Nightly / macOS app / Bundle (x86 64)

## Goal

Kixel Quest measured what the Plan lists and filed it here on its own. For each finding:

1. Diagnose its cause, starting from the culprit's diff and sessions where it has them.
2. Have a second session, one that did not write the diagnosis, try to refute it, and diagnose again when it does.
3. Fix it, accept it with the reason recorded in this Plan, or improve on it further. A fix carries the measurement that shows it.

Then look past the finding: make the related improvements the diagnosis turns up where they fit here, and add the rest as follow-up quests.

## Plan

Each finding keeps the comment Kixel Quest finds it by, so a later run that sees it again adds its sighting here instead of filing it anew.

### `scheduled Nightly / Software render`: failure

<!-- kixel.quest finding {"series":"scheduled Nightly / Software render","culprit":null} -->

- Series: [`scheduled Nightly / Software render`](https://github.com/moq-dev/studio/actions/runs/46037797310/attempts/1).
- 2026-11-29: 1 against a baseline of 0, +1, at [`cccf65a`](https://github.com/moq-dev/studio/commit/cccf65a3939b2a7ecb6fca6da4bfbb8e1542e697). Failed in run 46037797310 attempt 1; no run in the window before passed it.

### `scheduled Nightly / macOS app / Bundle (x86_64)`: failure

<!-- kixel.quest finding {"series":"scheduled Nightly / macOS app / Bundle (x86_64)","culprit":null} -->

- Series: [`scheduled Nightly / macOS app / Bundle (x86_64)`](https://github.com/moq-dev/studio/actions/runs/46037797310/attempts/1).
- 2026-11-29: 1 against a baseline of 0, +1, at [`cccf65a`](https://github.com/moq-dev/studio/commit/cccf65a3939b2a7ecb6fca6da4bfbb8e1542e697). Failed in run 46037797310 attempt 1; it last passed in run 45866292624, and the commits since are https://github.com/moq-dev/studio/compare/2bcb4f7e422458835803a4c57f177f27bb56ec55...cccf65a3939b2a7ecb6fca6da4bfbb8e1542e697.
