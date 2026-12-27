# [M] Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording

## Goal

Headless `moq-studio` fans the composed program out to any number of RTMP,
RTMPS, and WHIP destinations via `moq-egress` (Opus by default, optional
AAC for RTMP/RTMPS on Linux, macOS and Windows), persists
configured destinations cleanly across restarts in a `0600` sidecar file,
records crash-safe single-program fragmented MP4 files sharing the program's
canvas video and Opus audio encoders, and mounts `/api/v1/destinations/*` and
`/api/v1/recording/*` on the authenticated HTTP API. Both destinations and
local recording work even when no external MoQ relay is configured.

Non-goals: per-source ISO recording, dedicated recording video encoders,
per-scene recording pickers, `.unfinished` crash-repair remuxing, or desktop
OS keyring secret storage.

## Plan

Decided 2026-12-27 (maintainer `/quest-plan`): ✅ keep `moq-egress`
(RTMP/RTMPS/WHIP) and simple single-program
fMP4 recording (salvaging PR `#519`'s recorder simplification) in `m0`, reading
the mixer's local `moq_net::origin::Consumer` so direct egress and local
recording require no external MoQ relay.

Implementation steps:

1. **Wire `moq-egress` destinations and AAC into the actor `Engine`**:
   - Reuse `rs/moq-studio/src/destinations.rs` and `rs/moq-studio/src/sharing.rs`
     so destinations with identical encode settings share one encoder, and
     encoders run only while a destination subscribes.
   - `#563` enabled AAC for RTMP/RTMPS only on macOS (AudioToolbox) and
     Windows (Media Foundation). Remove `AudioCodec::unavailable()` from
     `sharing.rs` and drop both platform checks from the old
     `engine/outputs.rs` logic (`reconcile` and `Audio::open`).
   - Pass `Codec::Aac` with `Backend::Auto` to `moq_audio::encode` for
     RTMP/RTMPS destinations requesting AAC. The pinned
     `moq/rs/moq-audio/src/encode/backend/mod.rs` already selects the
     `oxideav-aac` software encoder on Linux. Report encoder errors on the
     affected destination without silently switching codecs. Default to
     Opus and reject AAC for WHIP. Relay and recording audio stay Opus.
   - Allow adding, toggling, updating, and removing destinations live while on
     air without interrupting other destinations or the MoQ relay, and allow
     going live directly to RTMP/WHIP when no MoQ relay URL is set.
   - Redact stream keys and WHIP URLs from `ApiState`, logs, and API
     responses.
2. **Persist destinations across restarts (`<show>.destinations.toml`)**:
   - Store configured destinations (id, kind, host/server URL, enabled flag,
     codec/quality preset, and secret stream key / WHIP URL) in
     `<show>.destinations.toml` beside `show.toml` (overridable via
     `--destinations <path>`), kept separate from shareable `show.toml`.
   - Write atomically with restrictive file permissions (`0600` on Unix) on
     every mutation and load automatically on startup so API-added
     destinations survive mixer restarts.
3. **Wire single-program crash-safe fMP4 recording**:
   - Subscribe directly to the program's local canvas H.264 track and live
     Opus audio track (sharing the program encoders when live; keeping the
     canvas video encoder alive even if relay uplink congestion disables the
     canvas rendition for live viewers).
   - Mux straight to crash-safe fragmented MP4 into `--recordings <dir>` with
     a clean sanitized `<show>-<timestamp>.mp4` name opened via `create_new`
     with numeric suffixing (`-2.mp4`, etc.) and clean rollover on canvas
     size/framerate changes.
   - Remove any leftover `.unfinished` repair or per-source ISO logic.
4. **Mount HTTP API routes**:
   - Expose destination and recording status in `ApiState` / `StateSnapshot`
     and mount `POST /api/v1/destinations`, `PATCH /api/v1/destinations/{id}`,
     `DELETE /api/v1/destinations/{id}`, `POST /api/v1/recording/start`, and
     `POST /api/v1/recording/stop` on the authenticated API router.
5. **Tests**:
   - End-to-end test pushing to a local `moq-rtmp` listener and WHIP endpoint
     without an external MoQ relay, verifying shared-encoder deduplication,
     `<show>.destinations.toml`
     persistence across restarts with `0600` permissions, and redacted
     `ApiState` snapshots.
   - Replace the Linux rejection test with an RTMP loopback that decodes
     AAC-LC while a second destination keeps receiving Opus. Verify WHIP
     rejects an AAC request.
   - Test verifying a recording spanning Go Live → End Stream produces one
     uninterrupted playable fMP4 with zero duplicate video encode sessions.

## Required

- [Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md) - provides the local program broadcast and actor lifecycle
- [Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md) - provides the authenticated `axum` router and `ApiState` DTOs where `/api/v1/destinations/*` and `/api/v1/recording/*` mount

## Related

- [Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md) - consumes `/api/v1/destinations/*` and `/api/v1/recording/*`
