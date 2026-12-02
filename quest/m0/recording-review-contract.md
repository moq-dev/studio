# [M] Unify recorder and REVIEW recording identity on disk

## Goal

Recordings written and repaired by Studio round-trip unambiguously into REVIEW
cards regardless of show-name length, source characters, same-second starts, or
repaired later segments, verified by a model-based filesystem test. Existing
legacy recordings remain discoverable; changing the MP4 container format is a
non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Keep a flat recordings folder with one shared structured filename contract
  between `record.rs` and `shelf.rs` (rejected: per-recording folder or sidecar
  manifest, which changes the user-visible recordings folder layout).

Share one naming and parsing module between `rs/moq-studio/src/record.rs`,
`rs/moq-studio/src/replay.rs` (for clip names), and `rs/moq-studio/src/shelf.rs`
(and `show::recorded` / `ui/review.rs` live card dedup) instead of maintaining
separate conventions:

- **Long show names (#302):** `program_stem` (`record.rs:738-764`) truncates
  show names past 130 UTF-8 bytes while `shelf::parse` (`shelf.rs:277-282`)
  matches the untruncated name, and `replay.rs` does not truncate clip names at
  all. Compute the truncated prefix plus a short deterministic hash suffix in
  one shared helper (covering both recordings and clips) so shows sharing a
  long prefix stay distinct and REVIEW matches what Studio wrote. Keep legacy
  untruncated prefixes readable.
- **Same-second collisions vs splits (#306):** `record.rs:248-255,791-819` uses
  1-second UTC stamps and overloads ` (n)` for both start-time collisions and
  program splits, and `Run.stem` does not carry the collision suffix into source
  files. Reserve a distinct per-recording collision token separate from the
  split segment number, carry it through program, source, split, and repair
  files, and group REVIEW cards by recording identity rather than `(show, stamp)`
  alone.
- **Repaired segment ordering (#307):** `shelf.rs:220,230,259` sorts program
  candidates by `(!repaired, path.len(), path)`, so a repaired later segment
  beats intact segment 1. Sort by segment number first, then prefer the
  repaired copy of that segment.
- **Unambiguous source names (#308):** `source_stem` (`record.rs:770-779`)
  allows `()` and `.`, while `shelf.rs:293-305` uses `find(".repaired")` and
  strips trailing ` (n)`, misparsing sources like `(2)`, `Camera (2)`, or
  `cam.repaired.left`. For new names, match `.repaired` only as the exact
  terminal suffix before `.mp4` and separate source names cleanly from
  structural segment and repair markers. In the legacy parser, continue to
  accept numbered repairs already emitted by older builds (such as
  `show <stamp>.repaired (3).mp4`) so existing playable repairs remain
  discoverable.
- **Model-based round-trip test (#313):** Add a filesystem model test driving
  the production recorder, split, repair, and `shelf::list` against a temporary
  directory and controlled clock over varied show/source names, same-second
  starts, splits, and repairs, printing a minimal replayable sequence on
  failure.

## Closes

- [#302](https://github.com/moq-dev/studio/issues/302)
- [#306](https://github.com/moq-dev/studio/issues/306)
- [#307](https://github.com/moq-dev/studio/issues/307)
- [#308](https://github.com/moq-dev/studio/issues/308)
- [#313](https://github.com/moq-dev/studio/issues/313)
