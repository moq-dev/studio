# [M] Simplify local recording to single-program fMP4 and drop per-source tracks

## Goal

Local recording writes a single crash-safe fragmented MP4 of the program by
remuxing the program's existing live encoder (or opening one program encoder
while off air), with no dedicated second encoder while live, no per-source ISO
recording, no `.unfinished` crash-repair remuxing, and no per-source H.264/Opus
track encoding in `moq-scene`.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ simplify local recording to
single-program fMP4 sharing the program encoder when live, dropping per-source
ISO recording, dedicated recording encoder, and `.unfinished` crash-repair
remuxing (rejected: keeping a dedicated recording encoder; keeping all).

Once viewer-side composition/Published independently and Replay are removed,
per-source ISO recording is the final consumer of per-source H.264/Opus tracks,
so removing it also eliminates per-source track encoding, local source
catalogs, and encode-session eviction logic in `rs/moq-scene/src/publish.rs`
and `source.rs`.

- Simplify `rs/moq-studio/src/record.rs` to subscribe to the program's
  existing broadcast tracks when live (or run one program encoder when off air)
  and mux directly to fragmented MP4, which stays playable on crash without a
  repair pass.
- Delete `rs/moq-studio/src/record/repair.rs`, `rs/moq-studio/src/recording_name.rs`
  (use a plain `<show>-<timestamp>.mp4` filename), per-source ISO recording
  (**Each source too**), and Settings > Recording's per-scene picker.
- Remove per-source H.264/Opus track publishing, local `sources` catalog
  generation, and session-eviction code from `rs/moq-scene/src/publish.rs`,
  `source.rs`, and `rs/moq-studio/src/engine.rs`.
- Update `README.md`, packaging smoke tests (`packaging/*/smoke.sh`),
  `rs/moq-studio/src/shots.rs`, and tests.

## Required

- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes published-source consumers of per-source tracks
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes replay and REVIEW consumers of per-source tracks and recording cards
