# [M] Pull remote broadcasts and media sources lazily on visual or audio demand

## Goal

`moq-scene::source::Sources` pulls video and audio tracks lazily on demand —
subscribing to and decoding video only for `Source::Broadcast` and
`Source::Media` entries that are visually demanded (on program, transitioning,
warming up for an impending Take/Cut, open off air, or requested as an active
thumbnail/greenroom tile), and decoding audio only for sources that are routed
into program (`heard` / live-heard) or actively metered for a connected producer
WebSocket client — instead of eagerly decoding every configured source in
`Collection::sources()`. Cutting to a cold scene warms newly demanded sources
briefly before switching program so viewers and recordings never see blank
frames from live sources.

Non-goals: changing `show.toml` schema, dropping instant zero-cost sources
(`color`, `text`, `image`), dropping unheard-guest peak meters when a producer
UI is connected (`doc/producer.md:53-55`), breaking greenroom guest presence
detection (driven by relay catalog announcements, not full video decode), or
implementing client-side WebGPU decoding.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ add demand-driven lazy source pulls in `moq-scene` and wire `moq-studio` to
compute exact visual + audio demand per source (preserving unheard-source peak
meters while a producer UI is connected and preventing blank frames on cold
cuts via bounded pre-roll warm-up).

Verified current gap on `main`:

- `rs/moq-scene/src/source.rs:544-568` (`Sources::sync_routed`) iterates
  `collection.sources().iter().filter(|(_, source)| source.opens())` and opens
  every `Broadcast` and `Media` source unconditionally.
- `rs/moq-scene/src/source.rs:975-1055` (`play`) subscribes to and decodes both
  video and audio tracks immediately on open, even when a source is absent from
  every active scene, thumbnail, and audio route.
- `rs/moq-scene/src/compositor.rs:950-985` already computes `on_air_sources`,
  `active_sources` (`program` + `off_air`), and `thumbnail_sources`, and
  `compositor.rs:741-742` skips any visible layer whose source has no decoded
  picture yet.
- `rs/moq-studio/src/engine/render.rs:370-382` (`update_peaks`) reads every
  open source's audio strip whether or not it is routed so the producer UI can
  display peak meters beside the Hear toggle (`doc/producer.md:53-55`).

Implementation steps:

1. **Demand model in `moq-scene::source` (`rs/moq-scene/src/source.rs`,
   `rs/moq-scene/src/compositor.rs`)**:
   - Introduce per-source `SourceDemand { pub video: bool, pub audio: bool }`
     passed to `Sources::sync_demand` (updating callers cleanly pre-1.0).
   - Expose `Compositor::demanded_sources(&self, collection) -> HashSet<&str>`
     covering `on_air_sources` (program + transitioning + top layer), `off_air`,
     and active thumbnails (scenes and source greenroom tiles).
   - **Video demand**:
     - For `Source::Broadcast`: keep lightweight catalog observation (or open
       on first demand) so natural dimensions (`width`/`height`) and online
       status remain available, and gate `play_video` strictly on `demand.video`
       (unsubscribing cleanly when demand drops to `false` without losing
       cached `picture_size`). When a broadcast is demanded for thumbnails only
       (greenroom tiles), release the video decoder once the thumbnail TTL
       expires (`Thumbnails::shown`).
     - For `Source::Media`: keep stopped/idle clips closed until played or
       visually demanded, and skip video decoding when a playing clip is
       audio-only (`demand.audio && !demand.video`).
   - **Audio demand & unheard peak-meter preservation**:
     - `demand.audio` is `true` for any source that is routed into program
       (`audio.heard || live_heard`) **or** actively metered — specifically,
       when at least one `/api/v1/ws` control client is connected and watching
       `tick` telemetry, `moq-studio` marks live `Broadcast` sources (and
       actively playing `Media` sources) as audio-demanded so unheard guest mic
       meters stay live beside the Hear toggle (`doc/producer.md:53-55`).
     - When no `/api/v1/ws` client is connected (headless/automated shows),
       unheard broadcasts do not subscribe to or decode audio tracks either.
       Stopped media clips never decode audio.
2. **Bounded cold-cut warm-up in `moq-studio`
   (`rs/moq-studio/src/engine/program.rs`)**:
   - Recompute visual + audio demand whenever scenes, items, `Take`/`Cut`,
     `SetOffAir`, transitions, audio routing, `/api/v1/ws` client count, or
     active thumbnail requests change, pushing updated demand into `Sources`
     without blocking the actor thread.
   - When `Take` or `Cut` targets a scene containing one or more **cold**
     visible `Broadcast` or `Media` sources (not currently warm in
     `Compositor::layers` / no decoded picture yet), immediately include the
     target scene's sources in visual demand (`warming_scene`) while holding
     the previous program scene on air until either every newly demanded source
     delivers its first picture (or reports an error) **or** a short bounded
     warm-up deadline elapses (e.g. `300 ms`), then commit the `Take`/`Cut`.
   - Scenes already open off air or already warm execute `Take`/`Cut` with zero
     warm-up delay. A superseding `Take`/`Cut`, `Panic`, or deletion of the
     target scene cancels any in-flight warm-up immediately.
   - Ensure `Studio::placeSource` (`js/studio/src/producer/studio.ts`) still
     receives natural source dimensions promptly from catalog metadata when
     placing a newly created source without leaving a permanent background
     video decode running.
3. **Verification**:
   - Add deterministic `moq-scene` and `moq-studio` tests proving:
     - A `Collection` with 12 configured `Broadcast` sources where 2 are on
       program + 1 off-air subscribes and decodes **only** those 3 video tracks
       (and with no WS client connected, decodes audio only for heard sources).
     - With a `/api/v1/ws` client connected, an unheard guest broadcast still
       populates live `peak_audio_levels` before pressing Hear while keeping
       its video track unsubscribed if not visible/thumbnailed.
     - Sending `POST /api/v1/scenes/{id}/cut` to a cold scene with an active
       broadcast warms the source before switching program and encodes **zero**
       blank program frames; cutting to a scene with an offline broadcast
       commits cleanly at the bounded warm-up deadline; and `Panic` / a newer
       `Cut` cancels warm-up immediately.
     - Greenroom guest presence and thumbnail requests still work and release
       video decoders once thumbnails stop being polled.
   - Run `just ci` (including `render-sw`).

## Related

- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - pairs lazy input pulls with single-submit output export
- [Clean up mixer benchmark crate pollution, binary fixture, and measurement bugs](/quest/m1/perf/cleanup-mixer-benchmark.md) - benchmark harness for 10+ source scaling
