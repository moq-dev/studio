# [S] Preserve CEF browser audio PTS on a positioned bus channel

## Goal

CEF browser sources preserve the presentation timestamp (`pts`) from
`on_audio_stream_packet` and write browser PCM onto a `bus.positioned`
channel with time-stretch instead of an unclocked `bus.live` channel, so
browser audio stays locked to its media timeline and never permanently drifts
from browser video after IPC stalls, trims, or underflows. `moq-scene` stays
strictly UI-free.

Non-goals: adding a fixed 50 ms video hold queue across cameras, displays, or
windows (ITU-R BT.1359's detectability limit is asymmetric — ~45 ms sound
early vs. ~125 ms sound late — so adding universal preview/program video
latency and GPU frame buffering for 60–90 ms late audio is not justified
without measured per-source end-to-end offsets; cameras commonly lag mics
instead per `README.md:1093-1094`), or fixing CEF's channel-count OOB guard
(owned by
[Fix CEF audio channel-count OOB read in browser helper](/quest/m0/resilience/cef-audio-bounds.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, narrowed in
`/quest-review`): ✅ forward CEF's `pts: i64` on `Event::Audio` and route
browser audio through `bus.positioned` with stretch (rejected: adding a
global 50 ms video hold queue on all local video sources, which adds visible
preview latency and GPU buffer retention for an offset inside BT.1359's
125 ms audio-late threshold).

Why this matters:

- In `rs/moq-scene/src/browser/host.rs:1026-1047`, `on_audio_stream_packet`
  ignores `_pts: i64` and sends raw interleaved PCM over the IPC socket into
  `bus.live` (`rs/moq-scene/src/source.rs:1394`).
- Because `bus.live` runs unclocked (`Correction::Fixed { pad: true, trim: true }`),
  every transient IPC hiccup, CEF audio callback stall, or ring trim/pad
  silently shifts browser audio permanently relative to browser video over a
  long stream (e.g., playing web video players, alerts, or interactive web
  pages).

Implementation steps:

1. **Forward CEF audio PTS over IPC (`rs/moq-scene/src/browser/{host.rs,protocol.rs,mod.rs}`)**:
   - Include `pts: i64` (milliseconds, as CEF delivers in
     `on_audio_stream_packet`) on `Event::Audio`.
   - Pass `(samples, pts)` out of the browser page receiver into
     `rs/moq-scene/src/source.rs`.
2. **Schedule browser audio on `bus.positioned` (`rs/moq-scene/src/source.rs`)**:
   - Open the browser source's audio channel with `bus.positioned` (using a
     bounded `stretch`, matching `playout`) instead of `bus.live`.
   - Anchor the first packet's `pts` to `kio::clock::now() + LEAD` mapped
     onto `Mixed::start()`, and place each subsequent packet at
     `anchor + (pts - first_pts)` (re-anchoring cleanly if CEF restarts its
     stream or jumps backward/past a large seek discontinuity).
3. **Tests**:
   - Add a paused-clock (`kio::clock`) unit test feeding browser audio
     packets with monotonic `pts` through a simulated IPC stall/burst and
     asserting the positioned bus aligns post-stall audio back onto its
     `pts` timeline rather than accumulating permanent offset.

Validation: `just ci` and `just render-sw` pass (plus
`cargo check -p moq-scene --features cef` where CEF is installed).

## Related

- [Fix CEF audio channel-count OOB read in browser helper](/quest/m0/resilience/cef-audio-bounds.md) - also touches `browser/host.rs:on_audio_stream_packet`
- [Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md) - also touches `browser/` IPC and `protocol.rs`
- [Play broadcast audio through moq_audio::playout](/quest/m0/audio-playout.md) - also uses `bus.positioned` in `rs/moq-scene/src/source.rs`
- [Audio is layers](/quest/m0/ux/audio-layers.md) - also touches `rs/moq-scene/src/source.rs`
