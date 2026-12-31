# [M] Add klaw state-machine models and proptest suites for moq-scene and engine

## Goal

Expand mechanical verification in `rs/moq-scene` and `rs/moq-studio`'s engine
with exhaustive `klaw` state-machine models (`Driver::media`,
`Driver::broadcast`, `Compositor` + `Effects`, `Outputs`, `record::Listing`,
expanded `mix/model.rs`) and `proptest` suites (`Effects::prepare`,
`edit/property.rs` gestures, `playout::Writer`, `Text`, `media::container`,
`Sharing`, `ladder`, `recording_name`, `engine::edit`, plus `feed/video.rs`
unit tests).

Non-goals: fixing acute `m0` runtime bugs (handled in the `m0` hardening
quests) or GPU performance batching (tracked in `quest/m1/perf/`).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): sequence brand-new
`klaw` state-machine models and broad `proptest` expansion suites into `m1` per
the settled `m0`/`m1` verification boundary in `quest/m0/README.md` and
`quest/m1/README.md`, keeping `m0` focused on shipping verified headless bug
fixes (rejected: bundling heavy new `klaw` and `proptest` suites into `m0`).

### `klaw` state-machine models

1. **`Driver::media` (`rs/moq-scene/src/source.rs`)**: model `play`, `stop`,
   `set_on_program`, looping `replay`, 0-duration clips, and late frames; prove
   no zero-time infinite loop, no stale frame from play `N` shown after
   `play(N+1)`/`stop`, and `Status::Ended` never reverts to `Live`.
2. **`Driver::broadcast` (`rs/moq-scene/src/source.rs`)**: model
   `available(Some/None)`, catalog switches (`video+audio`, `video-only`,
   `audio-only`, `still`, `empty`), track errors, and `Feed::stalled(now)`.
3. **`Compositor` + `Effects` pool (`rs/moq-scene/src/compositor.rs`, `effect.rs`)**:
   model visual vs audio edits, `retain`, `fit`, `cut`, `transition`,
   `set_off_air`, `set_thumbnails`, multi-target frames, source frame/clear,
   and `render` ticks; prove no stale target after any sequence, cached static
   overlays in any target survive past `RASTER_IDLE_FRAMES` ticks and evict
   once unused, `revision` advances iff a target redrew, and clean ticks emit
   zero submits.
4. **`Outputs` (`rs/moq-studio/src/engine/outputs.rs`)**: model
   `Live::reconcile` + `Sharing` multi-destination video refcounts,
   `retry_failed_encodes`, `retry_aac`, terminal encoder teardown, and
   `Video::phase` pacing.
5. **`record::Listing` (`rs/moq-studio/src/record.rs`) + `video: true` rollover tests**:
   exhaustively model `canvas-*` filtering, `self.last.is_none()` audio-only
   skipping, `largest_video` tie-breaking across canvas-resize rollovers, and
   `closing == true` while waiting for video; add deterministic `video: true`
   async tests.
6. **Expand `rs/moq-studio/src/mix/model.rs` & add `feed/video.rs` unit tests**:
   cover pre-first-pick, `Pick` drop while `next` is pending, and `Minus`; test
   `feed/video.rs` discontinuity forwarding, demand drop during subscribe, and
   track removal.

### `proptest` suites

- **`Effects::prepare` (`rs/moq-scene/src/effect.rs`)**: arbitrary valid
  `(Canvas, target_size, Rect, Crop, Shape, Vec<Filter>)` never panic, produce
  100% finite `Area`/`Uniform` fields, and keep raster extents within
  `1..=min(2*target, limit)`.
- **`rs/moq-scene/src/edit/property.rs`**: add random gesture IDs,
  `Source::Scene`, `Source::Text`, and compound drafts to prove `History`
  gesture merging (`Change::merge`) and `without_placements`.
- **`playout::Writer`, `Text`, and `media::container` (`rs/moq-scene/`)**:
  arbitrary clock jitter/stalls/overlapping writes never panic or overlap
  `self.end`; arbitrary UTF-8 + styles satisfy `draw().0 == bounds()` within
  `MAX_SIDE`/`MAX_GLYPHS`; arbitrary byte slices never panic in
  `media::container`.
- **Engine geometry & naming (`rs/moq-studio/`)**: replace unseeded
  `rand::rng()` in `sharing/test.rs` with deterministic `proptest` for
  `Sharing` + `Encode::size(canvas)`, and add `proptest` for
  `ladder::sizes`/`target`, `recording_name::stem`, and `engine/edit.rs`
  `Mutation::draft`.

Validation: `just ci` passes cleanly (including `render-sw` on Linux).

## Related

- [Harden moq-scene media playback, broadcast stalls, and edit history invariants](/quest/m0/scene-playback-and-media-hardening.md) - `m0` media/broadcast/edit bug fixes
- [Harden moq-scene compositor caching, invalidation, and effects math](/quest/m0/scene-compositor-and-effects-hardening.md) - `m0` compositor/effects bug fixes
- [Fix LiveController video flush race, shutdown leaks, and render-loop bugs](/quest/m0/live-lifecycle-and-shutdown-hardening.md) - `m0` engine lifecycle bug fixes
- [Sync guest return audio to ProgramClock, fix Slot generation race, and recover off-air audio](/quest/m0/audio-pipeline-sync-and-isolation.md) - `m0` audio pipeline fixes
