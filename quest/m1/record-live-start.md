# [XS] Recordings start at the live edge, keeping MAX_DELAY as the skip budget

## Goal

New recordings in `rs/moq-studio/src/record.rs` subscribe at the live edge
(`Delay::default().with_min(Duration::ZERO).with_max(MAX_DELAY)`), starting
each track at the first decodable group covering the live edge when the
subscription joins (at most one GOP early, rather than reaching back up to
`MAX_DELAY` across earlier groups), while keeping `MAX_DELAY` (2 s) as the
disk-stall skip budget. Continuation segments opened after a track replacement
retain the `MAX_DELAY` lookback so audio published while the prior segment
finalizes is not skipped.

Non-goals: a frame-exact click-time cutoff, surfacing `mp4::Export::stats()`
in the studio UI, bumping the `moq` submodule, or adding a user-facing
latency/quality setting yet.

## Plan

Decided 2026-12-06 (maintainer, `/quest-import`):

- ✅ Start new recordings at the live edge with `min: Some(Duration::ZERO)`
  and keep `max: Some(MAX_DELAY)` (2 s) as the disk-stall skip budget for now
  (rejected: keeping the 2 s pre-roll explicitly on new recordings; removing
  `max` to follow each track's `max_age` or capping at
  `hang::container::MAX_AGE`, which leaves remote guest tracks with
  `max_age: None` unbounded or waiting up to 30 s on a lost group; surfacing
  `mp4::Export::stats()`). In the future, the studio may allow configuring
  this to trade latency against quality.

Implementation guidance:

- In `rs/moq-studio/src/record.rs`, pass `Delay::default().with_min(Duration::ZERO).with_max(MAX_DELAY)`
  for new recordings and retain `MAX_DELAY` lookback (`with_min(MAX_DELAY).with_max(MAX_DELAY)`)
  for continuation segments spawned after a track replacement (`replaced == true`),
  so audio groups published while the previous MP4 finishes are not lost during
  segment rollover. `Delay::with_min` is already present in the pinned `moq`
  submodule (`moq/rs/moq-mux/src/container/consumer.rs`), so no `moq` upgrade
  is needed.
- Update `MAX_DELAY`'s doc comment in `rs/moq-studio/src/record.rs` to reflect
  that it is the disk-stall skip budget (and continuation-segment lookback),
  not a pre-roll on new recordings.
- Update `README.md`'s `### Recording` section (around line 2061), which
  currently states that every file starts with up to 2 s from before it opened,
  so it accurately describes live-edge start for new recordings and the overlap
  retained for continuation segments.
- Update the doc comments and assertions in
  `guests_record_into_their_own_files` and
  `records_a_regular_mp4_until_stopped` (`rs/moq-studio/src/record.rs`) to test
  subscription-time group-boundary start (excluding earlier groups well before
  `recorder.start(...)`, with expected duration bounded by the recorded span
  plus at most one group, or with test group boundaries aligned to
  `recorder.start`, so the test does not flake on a partial group), and keep
  coverage that continuation segments after a track replacement preserve
  audio across the handoff.

## Closes

- [#336](https://github.com/moq-dev/studio/issues/336)
