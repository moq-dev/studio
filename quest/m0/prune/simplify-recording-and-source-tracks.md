# [M] Simplify local recording to single-program fMP4 and drop per-source tracks

## Goal

Local recording writes a crash-safe fragmented MP4 of the program by remuxing
the program's video encoder (never spinning up a second hardware video encoder
while live), with no per-source ISO recording, no `.unfinished` crash-repair
remuxing, and no per-source H.264/Opus track encoding in `moq-scene`. When a
recording spans going live or ending a stream, or when uplink congestion
disables the canvas rendition for live viewers, the recording continues
uninterrupted; when [Audio is layers](/quest/m0/ux/audio-layers.md)'s Separate
recording mix differs from the stream mix, recording encodes its own Opus
audio track (CPU-only) and otherwise reuses the live Opus track.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ simplify local recording to
single-program fMP4 sharing the program video encoder when live, dropping
per-source ISO recording, dedicated recording video encoder, and `.unfinished`
crash-repair remuxing (rejected: keeping a dedicated recording video encoder;
keeping all).

Once viewer-side composition/Published independently and Replay are removed,
per-source ISO recording is the final consumer of per-source H.264/Opus tracks,
so removing it also eliminates per-source track encoding, local source
catalogs, and encode-session eviction logic in `rs/moq-scene/src/publish.rs`
and `source.rs`.

- Make the program's canvas video encoder run whenever it has any subscriber
  (live relay or local recorder) so going live or ending a stream mid-recording
  simply attaches or detaches the relay with no encoder handoff. While a
  recording is active, keep the canvas video encoder encoding even if a low
  uplink grant disables the canvas rendition in the live catalog for viewers
  (viewers still drop to the half-size rendition without starving the
  recording).
- Reuse the program's live Opus track when stream and recording audio mixes
  match; encode a separate Opus track only when the show's recording audio mix
  differs from the stream mix.
- Mux directly to fragmented MP4, which stays playable on crash without a
  repair pass. Keep the existing rollover to a new file if canvas size or
  framerate changes mid-recording.
- Delete `rs/moq-studio/src/record/repair.rs`, per-source ISO recording
  (**Each source too**), and Settings > Recording's per-scene picker. Simplify
  `rs/moq-studio/src/recording_name.rs` to a plain sanitized
  `<show>-<timestamp>.mp4` name opened with `create_new` and numeric suffixing
  (`-2.mp4`, etc.) so same-second starts and special characters or long show
  names never collide or fail.
- Remove per-source H.264/Opus track publishing, local `sources` catalog
  generation, and session-eviction code from `rs/moq-scene/src/publish.rs`,
  `source.rs`, and `rs/moq-studio/src/engine.rs`.
- Update `README.md`, packaging smoke tests (`packaging/*/smoke.sh`),
  `rs/moq-studio/src/shots.rs`, and tests.

## Required

- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes published-source consumers of per-source tracks
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes replay and REVIEW consumers of per-source tracks and recording cards
