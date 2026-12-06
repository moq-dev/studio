# [XS] Recordings start at the live edge, keeping MAX_DELAY as the skip budget

## Goal

`rs/moq-studio/src/record.rs` starts every recording at the live edge
(`Delay::default().with_min(Duration::ZERO).with_max(MAX_DELAY)`), keeping
`MAX_DELAY` (2 s) solely as the disk-stall skip budget instead of opening each
recording with up to 2 s of media from before the user clicked Record.

Non-goals: surfacing `mp4::Export::stats()` in the studio UI, bumping the
`moq` submodule, or adding a user-facing latency/quality setting yet.

## Plan

Decided 2026-12-06 (maintainer, `/quest-import`):

- ✅ Start recordings at the live edge with `min: Some(Duration::ZERO)` and
  keep `max: Some(MAX_DELAY)` (2 s) as the disk-stall skip budget for now
  (rejected: keeping the 2 s pre-roll explicitly; removing `max` to follow
  each track's `max_age` or capping at `hang::container::MAX_AGE`, which
  leaves remote guest tracks with `max_age: None` unbounded or waiting up to
  30 s on a lost group; surfacing `mp4::Export::stats()`). In the future, the
  studio may allow configuring this to trade latency against quality.

Implementation guidance:

- In `record()` (`rs/moq-studio/src/record.rs`), pass
  `moq_mux::container::Delay::default().with_min(Duration::ZERO).with_max(MAX_DELAY)`
  (or `Delay { min: Some(Duration::ZERO), max: Some(MAX_DELAY) }`).
  `Delay::with_min` is already present in the pinned `moq` submodule
  (`moq/rs/moq-mux/src/container/consumer.rs`), so no `moq` upgrade is needed.
- Update `MAX_DELAY`'s doc comment in `rs/moq-studio/src/record.rs` to state
  that it bounds only how far a stalled disk may fall behind before skipping,
  and remove the line describing pre-roll before recording starts.
- Update the doc comments and assertions in
  `guests_record_into_their_own_files` and
  `records_a_regular_mp4_until_stopped` (`rs/moq-studio/src/record.rs`) to
  expect live-edge start (no `MAX_DELAY` pre-roll from before
  `recorder.start(...)`). Verify that media produced well before
  `recorder.start(...)` is excluded from the recorded file while media
  produced after start is captured in full.

## Closes

- [#336](https://github.com/moq-dev/studio/issues/336)
