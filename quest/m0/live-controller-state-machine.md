# [M] Extract explicit LiveController state machine from Program

## Goal

Replace the 7 interacting lifecycle booleans and 4 duplicated failure-teardown
blocks in `rs/moq-studio/src/engine.rs` with an explicit, pure
`LiveController` state machine and decompose the 47-field `Program` monolith
into focused `ShowDoc`, `LiveController`, and `RenderLoop` components so every
relay, encoder, egress, and recording failure transition is deterministic and
exhaustively unit-tested.

Non-goals: changing the public `Engine` actor handle or thread model, changing
external HTTP/WS API routes, or implementing client-rendered 3D stages
(`#591`).

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **Scope & milestone:** ✅ extract `LiveController` and split `Program` in
  `m0` so relay/encoder/recording failure handling is unified before headless
  `m0` ships (rejected: leaving the 47-field `Program` struct and 4 duplicated
  teardown paths intact).

Implementation steps:

1. **Design a pure `LiveController` state machine (`rs/moq-studio/src/engine/live.rs`)**:
   - Model the live/relay/video/audio/egress/recording lifecycle explicitly
     (replacing `relay_requested`, `relay_connected`, `video_open_pending`,
     `video_failed`, `video_demand_seen`, `output_failed`, and ad-hoc
     `LiveState` mutations).
   - Accept typed inputs (`GoLive`, `EndStream`, `StartRecording`,
     `StopRecording`, `RelayConnected`, `RelayDisconnected`, `RelayClosed`,
     `RelayFailed`, `VideoOpened`, `VideoFailed`, `AudioFailed`,
     `DemandChanged`, `OutputsChanged`, `Shutdown`) and return a `Vec<Action>`
     (`DialRelay`, `CancelRelayDial`, `AbortRelay`, `CloseRelay`, `OpenVideo`,
     `StopVideo`, `StopRecorder`, `SyncOutputs`, `StopOutputs`,
     `ResetAllocator`) plus the derived `LiveState` and `render_error`.
   - Consolidate all 4 duplicated failure-teardown sequences
     (`engine.rs:1505-1535`, `1580-1610`, `2275-2295`, `2355-2380`) into one
     single transition table so relay-only vs egress-backed live sessions,
     recording independence, and shutdown draining never drift.
2. **Decompose `Program` (`rs/moq-studio/src/engine.rs`)**:
   - Split the 47-field `Program` struct into cohesive sub-structs owned by
     the program actor thread:
     - `ShowDoc`: `collection`, `history`, `dirty`, `scene_path`, `autosave`,
       `last_requested`.
     - `LiveController` + runtime handles (`relay`, `relay_dial`,
       `relay_watch`, `relay_close`, `video`, `audio`, `outputs`, `recorder`).
     - `RenderLoop`: `compositor`, `sources`, `mixer`, `clock`, `thumbnails`,
       `preview_readback`.
3. **Exhaustive deterministic unit tests**:
   - Add pure synchronous unit tests on `LiveController` covering all tricky
     interleavings without GPUs or sockets:
     - Relay dial fails with vs without active RTMP/WHIP destinations.
     - Relay drops while `VideoOutput` open is still pending.
     - Program video encoder fails while recording + direct RTMP destination
       are both active.
     - Program audio encoder fails mid-live (must stop relay, video, outputs,
       and recording together).
     - `EndStream` or `Shutdown` arrives mid-dial or mid-video-open.
     - Recording starts/stops independently of Go Live and across canvas
       resizes.

Validation: `just ci` and `just render-sw` pass.

## Related

- [state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md) - splits `ShowState` and `TelemetrySnapshot` inside `engine.rs`
- [pooled-gpu-export-and-readback](/quest/m1/perf/pooled-gpu-export-and-readback.md) - touches `VideoOutput` and `Outputs` export path inside `RenderLoop`
