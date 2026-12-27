# [M] Build actor-owned headless Engine on moq_mux::Clock

## Goal

Replace the legacy lock-heavy desktop `Engine` in `rs/moq-studio` with a
clean, actor-owned headless mixer engine running one show per process: a
dedicated `program` thread exclusively owns `moq_scene::Compositor` and
`Sources`, processes edits and scene commands over a bounded channel,
publishes immutable `Arc<StateSnapshot>` state for API readers, stamps program
video and Opus audio directly onto `moq_mux::Clock` via
`moq_audio::encode::Clock::Host`, encodes H.264 simulcast (full + half size)
over a single optional MoQ relay, and flushes all active and retired encoders
before finishing the broadcast catalog on shutdown.

Non-goals: HTTP/WS server routes (owned by
[Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md)),
guest room JWT signing and mix-minus (owned by
[Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md)),
or RTMP/WHIP egress and local recording (owned by
[Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording](/quest/m0/mixer/egress-and-recording.md)).

## Plan

Decided 2026-12-27 (maintainer `/quest-plan` + delegated Round 3 decisions):
✅ build the actor-owned `Engine` directly in `m0` instead of patching the
old 5,908-line `Mutex<State>` desktop engine; single-show daemon per process;
single optional MoQ relay (no failover relay); and stamp video/audio onto
`moq_mux::Clock` with `Clock::Host` from day one.

Implementation steps:

1. **Actor-owned `Engine` (`rs/moq-studio/src/engine.rs`)**:
   - Move `Collection`, `History`, `Sources`, and `Compositor` exclusively
     onto the `program` actor thread (zero shared `Mutex<State>`).
   - Accept typed commands (`ApplyEdit`, `Undo`, `Redo`, `Take`, `Cut`,
     `SetOffAir`, `SetAudio`, `Play`, `Stop`, `AddTopItem`, `UpdateTopItem`,
     `DeleteTopItem`, `Panic`, `GoLive`, `EndStream`, `Shutdown`, plus
     extension hooks for guests, egress, and recording) over a bounded
     channel with `oneshot` replies.
   - Route `Play` and `Stop` by source name to media feeds, rejecting
     non-media sources. Edit `Collection::top` via `Layer::top()` with the
     same stable item IDs, ordering and undo history as scene items.
   - Leave `heard` unchanged on off-air edits. Set `heard = true` for newly
     visible sources atomically with Take, Cut or placement on program.
     Never clear `muted` on a scene change. A producer switching **Hear**
     off sets `muted = true` so taking the source again cannot reopen it.
   - Handle **Panic** in one actor step. Mute all microphone and guest
     inputs (including the host's broadcast), hide every top item, cancel
     any transition and cut immediately to blank. Apply the audio and video
     changes at the same program boundary and emit one revision. Keep live
     outputs and recording running.
   - Publish immutable `Arc<StateSnapshot>` (current `Arc<Collection>`,
     optional program/off-air `SceneId`s, undo/redo labels, media playback
     state, source statuses, peak audio levels and live/health state)
     via `tokio::sync::watch` (or
     `ArcSwap`) so API/WS readers never block the render loop.
   - Auto-save `show.toml` atomically on a debounced background task when
     `Collection` changes, refusing to overwrite unexpected external changes.
2. **Unified `moq_mux::Clock` video and audio timestamps**:
   - Keep `moq_audio::bus::Driver` sample-exact on monotonic `start: Instant`
     for `moq_audio::playout::Mix` and media clips.
   - Stamp program video frames from `program.clock.capture(tick)` (monotone
     floor above previous PTS) and encode program Opus audio with
     `moq_audio::encode::Clock::Host`, mapping each bus block's `Instant`
     through `clock.capture(block_at)` so video PTS, audio PTS, and
     `catalog.sync.clock` stay locked across host clock slew and suspend.
3. **Clean RAII Go Live and graceful tail flush (`#505`)**:
   - Publish full + half-size H.264 simulcast (using hardware encoders when
     available, OpenH264 fallback) and Opus stereo audio to a local
     `moq_net::origin::Producer` that the optional MoQ relay session,
     `moq-egress`, and local recorder all subscribe to independently.
   - Use RAII lifecycle guards so panic, cancellation, or shutdown always
     transitions cleanly back to `Off` and **joins all active and retired
     video/audio encoders before finishing the broadcast catalog and closing
     the relay session** (closing `#505`).
   - Run the program canvas encoder whenever *any* subscriber (relay, egress,
     local recording, or off-air producer preview) is attached, so starting or
     stopping a stream never interrupts an active recording or egress
     destination.
   - **Producer preview support (on-air, off-air, and relay-free)**:
     - Keep on-demand readback of the composed stage (off-air while
       editing, otherwise program) for bearer-authenticated JPEG frames
       available even when a private MoQ preview is active.
       Keep the stage out of the public program and guest feeds.
     - Only publish `<broadcast>.preview` on demand when relay policy
       hides it from discovery and denies reads to anonymous clients,
       viewers and guests, and a separate read-only `--preview-token`
       grants producer access to that path. Verify those grants at setup
       before announcing anything. A token alone cannot establish isolation.
       Never publish preview on an open-read relay. If isolation cannot
       be verified, use JPEG. Recheck on reconnect and withdraw preview
       if the private grant is lost.
4. **Tests**:
   - Deterministic `kio::clock` test with +100 ppm wall skew over 2 simulated
     hours and a 10 s suspend verifying video/audio PTS and `wall_clock(pts)`
     stay synced.
   - Shutdown/cancellation test verifying encoder tail frames land before
     catalog close (`#505`).
   - Trigger Panic during a fade with live microphones, guest audio and
     a visible top layer. Check the next program output is blank with
     those inputs muted and no intermediate snapshot or transition frame.
   - Switch **Hear** off in A, cut to B and take A again. Verify guest
     and media tones stay silent until the producer explicitly unmutes.
   - Software-render test (`just render-sw`) going live to a local
     `moq-relay` and decoding the composed program.
   - With distinct stage and program frames, test before and during Go Live
     that an open-read relay gets no preview announcement or frames, even
     with a token configured. On a protected relay only a producer can
     discover and decode the preview. Verify viewers see only program.

## Required

- [Delete native egui app, vcam crates, packaging, and desktop dependencies](/quest/m0/retire-desktop/delete-desktop-app.md) - clears the legacy desktop `engine.rs` callers
- [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md) - establishes the pure-headless `moq-scene` source API
- [Simplify moq-scene Collection model for single-canvas per-source mixing](/quest/m0/scene/simplify-collection-model.md) - establishes the single-canvas, per-source audio `moq-scene` API

## Closes

- [#505](https://github.com/moq-dev/studio/issues/505)

## Related

- [Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md) - drives this actor engine over HTTP/WS
- [Fix media-clip audio timing under concurrent software rendering](/quest/m0/media-quality/media-audio-timing.md) - `moq-scene` clip timing contention on the same program bus
