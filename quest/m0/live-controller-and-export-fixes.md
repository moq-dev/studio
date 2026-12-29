# [M] Fix LiveController output transitions, ReadCache preview bugs, and shared GPU scale pipeline

## Goal

Fix the verified `LiveController` state-machine regressions from `#610` and the
JPEG `ReadCache` / GPU export pool bugs from `#602` so direct egress failures
surface cleanly, `EndStream` never stalls the actor thread,
`GET /api/v1/preview/frame` never returns stale or wrong-stage JPEGs, and GPU
scaling shares one compiled pipeline across slots/sizes (laying direct
groundwork for `m1/perf/single-submit-export-pipeline.md`) while keeping export
VRAM bounded.

Non-goals: fusing compositor, downscale, and encoder export into one
`queue.submit()` (owned by
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)),
switching `LiveController` to fail-whole on relay/video blips, or changing
preview transport (owned by
[same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md)).

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

- **`LiveController` policy:** ✅ keep partial survival for relay and
  program-video failures, fix `Session::Local` to stop cleanly when all
  destinations fail, keep `State::Connecting` reporting `LiveState::Starting`
  until at least one output is `Live`, and retain terminal destination errors
  until the next `GoLive` or destination edit (rejected: keeping
  `State::Connecting` as `LiveState::Live`; switching to fail-whole).
- **Shared scale pipeline + bounded export pool:** ✅ share one compiled
  scale `RenderPipeline` / `ShaderModule` / `BindGroupLayout` / `Sampler`
  across slots/sizes (which compounds directly into `m1`'s single-submit export
  pipeline instead of being throwaway work) and shrink idle `Pool.slots` when
  egress stops (rejected: deferring shader duplication to `m1`; building an
  elaborate worker-side scheduler that `m1` replaces).

Implementation steps:

1. **Fix `LiveController` and `Program` lifecycle (`rs/moq-studio/src/engine/live.rs`, `engine.rs`, `engine/outputs.rs`)**:
   - **Stop `Session::Local` cleanly on total destination failure (`rs/moq-studio/src/engine/live.rs:135-136,208-222`)**:
     When `relay_configured == false` and enabled destinations were started (or
     `Live::new` failed), receiving `OutputsChanged(false)` must transition
     `Session::Local` to `Session::Off` rather than leaving `needs_video()` true
     and opening an unused program H.264 ladder. Keep the relay-free
     no-destination local-preview/GoLive behavior only when no enabled
     destinations were requested.
   - **Keep `State::Connecting` as `LiveState::Starting` (`rs/moq-studio/src/engine/outputs.rs:95-103`, `rs/moq-studio/src/engine/live.rs:99-107`)**:
     Distinguish *viable* outputs (connecting/retrying/live, which keep a
     session alive) from *live* outputs (`State::Live`, which promote
     `LiveState::Starting -> LiveState::Live`), so `GoLive` does not jump
     directly to `Live` before an ingest or encoder opens.
   - **Retain terminal destination errors without stalling the next `GoLive` (`rs/moq-studio/src/engine/live.rs:213,218,225`, `rs/moq-studio/src/engine/outputs.rs:78-87,281,360-382`)**:
     Keep dropping pushes and shared encoders on total failure (`Outputs::stop()`)
     so `Live::reconcile` (`rs/moq-studio/src/engine/outputs.rs:281`) always
     redials on the next `GoLive` and never reuses an old-size encoder after a
     canvas resize. Before clearing `live.pushes` / `self.error`, copy each
     terminal destination error into a separate
     `last_errors: HashMap<destinations::Id, String>` (plus
     `last_setup_error: Option<String>`) consulted by `Outputs::snapshot()`,
     clearing those retained errors on the next `GoLive`, `EndStream`, or edit/
     removal of the affected destination.
   - **Make `EndStream` non-blocking and handle `GoLive` during `Ending` (`rs/moq-studio/src/engine.rs:1250-1269,1763-1770`, `rs/moq-studio/src/engine/live.rs:189`)**:
     Avoid blocking the program actor thread on `VideoOutput::flush()` and
     `VideoOutput::stop()` (`thread.join()`) during `EndStream`, and wait for
     any in-flight `relay_close` before completing `Session::Ending -> Session::Off`.
     Because `Session::Ending` is now observable across commands, queue a
     `GoLive` received while `Session::Ending` (`pending_go_live: bool`, cleared
     if another `EndStream` or `Shutdown` arrives) and automatically start it on
     `Ended` so a fast `POST /live/stop` + `POST /live/start` restart is never
     silently dropped.
   - **Allow `StartRecording` to recover after `AudioFailed` (`engine.rs:1557-1574,1941-1946`)**:
     Extract shared `ensure_audio()` helper used by both `start_live()` and
     `StartRecording` (and clear `audio_error` in `LiveController` when
     re-opening succeeds).
   - **Stop leaking video opener threads past `Engine::shutdown()` (`rs/moq-studio/src/engine.rs:1707-1732`, `rs/moq-studio/src/engine/outputs.rs:422-470`)**:
     Replace `spawn_video_open`'s detached OS thread + new Tokio runtime
     (`.expect()` panic) with a tracked task (`spawn_blocking` on the existing
     runtime handle, matching `rs/moq-studio/src/engine/outputs.rs:422`) and await/cancel pending program
     and destination video openers during `Engine::shutdown()`.
   - **Avoid spurious video opens on already-closed relays & recursive `SyncOutputs` (`engine.rs:1207-1210,1634-1648`)**:
     Check whether `relay.monitor().state().phase` is already `Closed` before
     feeding `RelayConnected`, and queue follow-up `OutputsChanged` iteratively
     instead of calling `self.transition(...)` recursively.
2. **Fix `ReadCache` and `RenderLoop::readbacks` (`rs/moq-studio/src/engine.rs`)**:
   - **Fix off-air/program same-revision collision and post-mutation staleness (`rs/moq-studio/src/engine.rs:463-466,1772-1805,2205-2221`)**:
     Key preview cache validity by `(stage_kind: Program | OffAir, revision)` so
     closing off-air when both `program` and `preview` drew on the same
     `render_revision` cannot serve the closed off-air JPEG as program.
     Mark the preview dirty on `Cut`, `Take`, `SetOffAir`, `Panic`, `Edit`,
     `Undo`, `Redo`, and `fit` (clearing `ReadCache`'s preview entry); while
     preview is dirty, **queue** `handle_preview` replies until after the next
     `Compositor::render` tick completes (mirroring `request_thumbnail` /
     `answer_thumbnails`) instead of reading back the pre-mutation texture or
     closed off-air target immediately.
   - **Coalesce concurrent `/api/v1/preview/frame` requests (`engine.rs:1772-1805,2369-2372`)**:
     Queue concurrent callers waiting on an in-flight preview readback (and
     retry when `Readback::copy` returns `Ok(None)`), matching `thumbnails.rs`
     instead of failing with HTTP `400`.
   - **Use LRU eviction for `RenderLoop::readbacks` (`rs/moq-studio/src/engine.rs:2374-2391`)**:
     Replace arbitrary `HashMap::keys().next()` eviction so thumbnail polls
     cannot thrash and reallocate the full-canvas preview `Readback` buffer.
3. **Share one compiled scale pipeline and shrink idle export slots (`rs/moq-studio/src/engine/export.rs`, `rs/moq-scene/src/scale.rs`)**:
   - Shrink `Pool.slots` back down to `capacity.max(SLOTS)` (dropping unheld
     excess `FrameTexture`s once `Arc::strong_count == 1`) after egress
     destinations stop, and truncate every live `Scale`'s `slots` vector in
     lockstep (clearing cached `Scaler::last` / `Scaler::bind` texture clones
     for removed slots) so full-canvas and scaled VRAM are actually freed while
     another output at the same size stays open.
   - Extract a reusable GPU scale pipeline (shared `ShaderModule`,
     `RenderPipeline`, `BindGroupLayout`, `Sampler`) in `moq-scene::scale` so
     multiple output sizes and ring slots allocate only their lightweight output
     texture + cached source bind group rather than recompiling WGSL per slot,
     and use per-slot locking in `export::Scale` so workers on different slots
     do not serialize on one mutex.

Validation: unit tests in `engine/live/test.rs` (including `Session::Local` failure, `Connecting` vs `Live`, error retention plus `GoLive` redialing after terminal failure, `EndStream` followed immediately by `GoLive` while `Ending`, and `StartRecording` recovery after `AudioFailed`), `render-sw` tests for off-air-to-program same-revision preview cache eviction, post-cut `/preview/frame` waiting for the post-mutation render, concurrent `/preview/frame` coalescing, `default_destination_policy_refuses_loopback_ingests` asserting `live == "off"` and `canvas_opens == 0`, and verifying `Pool` + live `Scale` shrinking actually drops excess `FrameTexture` references (`Weak::upgrade().is_none()`); `just ci` and `just render-sw` pass.

## Related

- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - also modifies `engine/export.rs` and `LiveController::can_resize`
- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - reuses the shared scale pipeline when fusing scaling into the compositor tick's single `CommandEncoder`
