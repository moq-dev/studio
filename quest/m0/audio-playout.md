# [M] Play broadcast audio through moq_audio::playout

## Goal

Guest and broadcast audio plays through `moq_audio::playout`, and studio's
duplicate placement code is deleted.

## Plan

Studio's copy in `rs/moq-scene/src/playout.rs` has drifted from `moq play`:

- It caps delay at 2 s `MAX_DELAY` (`rs/moq-scene/src/playout.rs:37`) versus
  `moq_mux::container::DELAY_MAX` (10 s).
- It drops late sounds instead of following the lag rule in `moq`'s
  `doc/concept/audio-jitter.md`.
- It lacks declared-silence (comfort noise), utterance, and hole-fill handling.

Implementation steps:

- Keep `moq-audio`'s `playback` feature off in `rs/moq-scene/Cargo.toml` so
  default builds keep playing broadcast audio without linking `libasound`
  (`moq_audio::playout` and its `bus` output are always compiled on `moq`'s
  `main`, with no feature gate or crates.io release required).
- Play each broadcast's audio (`play_audio` in `rs/moq-scene/src/source.rs`)
  with `playout::Playout` on the broadcast's `sync::Producer`, writing through
  `playout::Mix::new(bus, strip, start)` where `start` is `Mixed::start`
  (`Mixed::start()` in `rs/moq-scene/src/source.rs`).
- Delete `Hold` (`rs/moq-scene/src/playout.rs:71`), `follow` (`:134`), `gone`
  (`:151`), and the broadcast path of `Writer` (`:161`). Replace `play_video`'s
  (`rs/moq-scene/src/source.rs:1858`) use of `Hold` with `sync::Track` directly
  (or `sync`'s own notification if provided) and update or remove
  `follow_audio` (`:1670`) if
  [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)
  has not removed it yet. Keep `Writer`'s exact path only if media/replay
  sources still need it (noting
  [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md)
  removes replay sources).
- Move the stretch, write-lead, and "a sound stall leaves the pictures on their
  moments" tests onto the library path, or delete duplicates already covered by
  `moq-audio`'s `playout` tests.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in moq_audio::playout

## Closes

- [#384](https://github.com/moq-dev/studio/issues/384)

## Related

- [Audio is layers](/quest/m0/ux/audio-layers.md) - open PR [moq-dev/studio#359](https://github.com/moq-dev/studio/pull/359) also edits `rs/moq-scene/src/source.rs`
