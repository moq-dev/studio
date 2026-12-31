# [M] Fix LiveController video flush race, shutdown leaks, and render-loop bugs

## Goal

Eliminate verified lifecycle, shutdown, encoder-drain, and preview-cache bugs
across `rs/moq-studio`'s engine (`engine.rs`, `engine/live.rs`,
`engine/live/model.rs`, `engine/program.rs`, `engine/outputs.rs`,
`engine/export.rs`, `engine/render.rs`, `engine/thumbnails.rs`, `record.rs`),
make `LiveController` and tracked `JoinSet`s the single source of truth for
video/relay/output handles, and update the existing `engine/live/model.rs`
`klaw` model plus targeted `kio::clock::Manual` tests so these bugs cannot
regress.

Non-goals: audio thread/clock pipeline (handled in
[audio-pipeline-sync-and-isolation](/quest/m0/audio-pipeline-sync-and-isolation.md)),
autosave/destination-store persistence (handled in
[autosave-cas-and-persistence-safety](/quest/m0/autosave-cas-and-persistence-safety.md)),
brand-new `Outputs`/`record::Listing` `klaw` models and `proptest` suites
(sequenced into `m1` in
[scene-and-engine-klaw-proptest-proofs](/quest/m1/scene-and-engine-klaw-proptest-proofs.md)
per the settled `m0`/`m1` split), or single-submit GPU export batching (tracked
in [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): split engine
lifecycle hardening from audio sync and autosave persistence so all three `m0`
quests land in parallel, tighten the existing `engine/live/model.rs` `klaw`
model directly alongside the `LiveController` fix, and defer brand-new
`Outputs`/`record::Listing` `klaw` models and `proptest` suites to `m1`
(rejected: one `[L]` engine+audio+autosave mega-quest; reversing the settled
`m0`/`m1` boundary for new verification suites).

### Verified defects to fix

1. **`EndStream` `StopVideo` steals `VideoOutput` before `FlushVideo`, racing `relay.close()` (`engine/live.rs:147-172, 241-258, 330`, `engine/program.rs:344-348, 1066-1148`)**:
   - On `EndStream` with `!recording && !demand`, `LiveController` pushes
     `Action::FlushVideo`, sets `Session::Ending`, and then `reconcile_video()`
     appends `Action::StopVideo`. `Program::transition` immediately detaches
     `self.handles.video` into `video_stops`, leaving `program.rs:1091`
     (`let video = (!keep_video).then(|| self.handles.video.take()).flatten();`)
     always `None`. `relay.close().await` runs immediately while tail frames
     are still encoding.
   - Unify `EndStream` / `FlushVideo` / `StopVideo` ownership in
     `LiveController` so `FlushVideo` hands `VideoOutput` cleanly to `end_live`
     and `relay.close()` never runs before `video.stop()` completes.
2. **Untracked / parallel video openers & leaked retired encoders past `Engine::shutdown()` (`engine/live.rs:161-162, 285, 322-327`, `engine/program.rs:646-665, 957-1007`, `engine/outputs.rs:155-161, 514-520`)**:
   - `CanvasChanged` during `Video::Opening` or `VideoCancelled` followed by
     `DemandChanged`/`StartRecording` spawns a second concurrent
     `VideoOutput::new` on the same broadcast/catalog and overwrites
     `self.handles.video_open`, losing its `JoinHandle`.
   - `spawn_off_air_video_open()` (`program.rs:981-1007`) spawns an untracked
     detached OS thread with `.expect(...)` panics and is never joined on
     `Shutdown`.
   - `Shutdown` (`program.rs:647-651`) does not drain `self.events` after
     awaiting `video_open`/`ending`, leaving newly opened `VideoOutput`s to
     drop synchronously after `stopped = true`.
   - `Outputs` (`outputs.rs:514-520`) retires destination encoders via
     fire-and-forget `spawn_blocking` not awaited by `Outputs::drained()`.
   - Track all openers and retiring encoder workers (program, off-air, and
     destinations) in `JoinSet`s drained before `Shutdown` finishes, enforce
     the single-opener invariant, and eliminate `.expect()` thread-spawn
     panics.
3. **`Engine::shutdown()` skipped join and `Engine::drop` `strong_count` race (`engine.rs:367-388, 545-572`, `engine/program.rs:681-691`)**:
   - `Program::run` sets `self.stopped.send_replace(true)` (`program.rs:681`)
     *before* `relay.close().await` (lines 685-690). If `Engine::shutdown()`
     enters when `self.stopped()` is already `true` (`engine.rs:547`), it
     returns `Ok(())` without joining `self.join`, returning before
     `relay.close()` finishes.
   - `Engine::drop` (`engine.rs:373`) checks `Arc::strong_count(&self.join) != 1`,
     which races concurrent drops of the last two `Engine` clones and can skip
     shutdown/join entirely.
   - Replace `Arc::strong_count` with an inner `Arc<ShutdownGuard>`, and ensure
     `Engine::shutdown()` always joins the program thread (including when
     `self.stopped()` is already `true`) before returning.
4. **Live/output state & error handling fixes**:
   - `engine/live.rs:200-203, 223-225`: preserve `self.output_live` when a
     duplicate `GoLive` arrives on an already-active session (prevents
     `Live -> Starting` regression during destination retry).
   - `engine/outputs.rs:144-171, 331-360, 587-612`: drop `push.destination`
     when its shared `Video` or `live.aac` hits terminal failure while keeping
     terminal error status and retry support, so failed destinations do not
     hold open RTMP/WHIP sessions while another output/relay keeps the show
     alive.
   - `engine/program.rs:235, 334-337`: remove dead `LiveHandles::relay_close`
     and abort `self.handles.relay_watch` on `Action::CloseRelay`.
5. **Preview/thumbnail cache, export ring, rung recovery, telemetry, and recording durability**:
   - `engine/program.rs:1591-1616`: update `read_cache` revisions from the
     new compositor frame *before* answering `preview_waiting`/`preview_retry`.
   - `engine/thumbnails.rs:58-105`, `engine.rs:505`: deduplicate in-flight
     thumbnail encodes (matching `preview_inflight`) and stamp `ReadCache.asked`
     on the actor's clock so caller/actor `Manual` clocks cannot diverge.
   - `engine/render.rs:148-156, 268-279, 342-355`, `engine/canvas.rs:42-67`:
     recover bandwidth-disabled `canvas-{gen}` rungs when unwatched or on
     allocator reset; `break 'frames` on fatal GPU copy/readback error; do not
     mutate `readback_lru` before `Readback::new()` succeeds.
   - `engine/program.rs:1632-1643, 1659-1686`, `engine/export.rs:124-143`:
     account for simultaneous `program` + `off_air` (and retiring workers) in
     `Tick.capacity` so off-air frames aren't dropped at full queue depth;
     compute `health.encoder_load` over a sliding window instead of a single
     tick's `0`/`1`/`2` frame swap.
   - `record.rs:212-222, 380-401`: sync the parent directory after creating
     new fMP4 segment files (matching `autosave.rs`).

### Verification

- **Tighten existing `engine/live/model.rs` (`klaw::Machine`)**: model
  asynchronous openers, `FlushVideo` vs `StopVideo` ownership before
  `CloseRelay`, and duplicate `GoLive` while active with `output_live && !live`.
- **Targeted `kio::clock::Manual` regression tests** for `EndStream` flushing
  video before `relay.close()`, `Engine::shutdown()` joining the thread even
  after `stopped == true`, `PreviewFrame` revision invalidation, failed
  destination encoder dropping `push.destination`, and simultaneous `program`
  + `off_air` export ring saturation.

Validation: `just ci` passes cleanly (including `render-sw` on Linux).

## Related

- [Sync guest return audio to ProgramClock, fix Slot generation race, and recover off-air audio](/quest/m0/audio-pipeline-sync-and-isolation.md) - sibling engine quest for audio encoding and clock sync
- [Fix autosave CAS external-deletion bug, shutdown clobber, and MediaRoot exclusions](/quest/m0/autosave-cas-and-persistence-safety.md) - sibling persistence quest
- [Add klaw state-machine models and proptest suites for moq-scene and engine](/quest/m1/scene-and-engine-klaw-proptest-proofs.md) - `m1` `klaw` models for `Outputs` and `record::Listing` plus `Sharing`/`ladder`/`recording_name`/`edit` `proptest` suites
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - downstream GPU export batching
