# [S] Make replay clip saving create its directory and finish atomically

## Goal

Saving a replay clip creates the recordings directory when absent, publishes
the final numbered MP4 atomically only after finalization, and completes
cleanly on normal shutdown so quitting mid-save never leaves an empty or
partial MP4. Changing clip encoding or naming format is a non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Bundle both clip-saving bugs in one quest covering `replay.rs` and
  shutdown tracking.

Changes:
- Call `create_dir_all(dir)` before writing in `rs/moq-studio/src/replay.rs`
  (matching `record.rs:803` and `markers.rs:251`). Do not truncate show names
  here; long show-name clip truncation belongs with the shared writer/parser in
  [recording-review-contract.md](/quest/m0/recording-review-contract.md) so
  REVIEW continues to match clip filenames.
- Write the clip into a `tempfile::NamedTempFile` in `dir`, finalize and sync
  it, then publish to `<show>-clip-N.mp4` via `persist_noclobber` looping over
  `N = 1..` so neither cancellation nor a crash leaves an empty or partial MP4
  under a final name. If cleaning up abandoned clip staging files at launch,
  use a distinct clip-staging marker and delete only after confirming no active
  writer holds it (do not reuse `record.rs`'s `.unfinished` repair path).
- Track in-flight clip save tasks instead of detaching `self.runtime.spawn` in
  `rs/moq-studio/src/controls.rs:907-916`, and await them in `shutdown()`
  (`rs/moq-studio/src/main.rs:264-275`).
- Add tests covering a nonexistent recordings directory and drop/shutdown
  during save.

## Closes

- [#301](https://github.com/moq-dev/studio/issues/301)
- [#305](https://github.com/moq-dev/studio/issues/305)
