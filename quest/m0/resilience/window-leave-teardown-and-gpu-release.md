# [S] Fix Window::leave teardown order, closing control guards, and off-air probe GPU lifetime

## Goal

Leaving or renaming a show (`Window::leave`) releases `Studio` (`Hotkeys` and
off-air preflight tasks) before shutting down the `Engine`,
`Controls::reserve_close` and `Recorder::close` refuse every state-mutating
and recording-starting action (including the hotkey thread's `Action::Scene`
path) once closing begins, and off-air encoder probes (`probe::probe`) cancel
promptly on `Ready::drop` or `Engine::stop` and hold `Arc<Engine>` so
`Engine::release` waits for them on quit (and automatically on show switches
once
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)
adds `Engine::release()` to `Window::leave`) without any detached probe thread
submitting GPU/encoder work after `main()` exits.

Non-goals: calling `Engine::release()` inside `Window::leave` or draining
`App::Opening` on exit (owned by
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)),
or cancelling in-flight `Engine::go_live` / `"follow"` threads (owned by
[Cancel in-flight go-live on stop, guarantee unwatch on close, and block post-stop relay follows](/quest/m0/resilience/live-shutdown-and-go-live-cancellation.md)).

## Plan

Why this matters:

1. **`Window::leave` runs `shutdown(&engine)` before `studio.release()` and `Controls::closing` only guards `GoLive`**:
   - `Window::leave` (`rs/moq-studio/src/main.rs:614-656`) calls `shutdown(&engine, &self.opener.runtime)` (which can block for 3s+ in `engine.close()` and `engine.recorder.done()`) *before* calling `studio.release(&self.render)` (`main.rs:643`), leaving the `Hotkeys` firing thread (`rs/moq-studio/src/hotkeys.rs:450-475`) active for the entire shutdown window.
   - `Controls::reserve_close` (`rs/moq-studio/src/controls.rs:558-570`) sets `self.closing = true`, but `Controls::fire` (`controls.rs:395-450`), `Controls::press` (`controls.rs:742-760`), and the hotkey thread's `Action::Scene` arm (`hotkeys.rs:464-468`, which calls `controls::take(&mut state, name)` directly) only check `self.closing` inside `Action::GoLive`; `Action::Record`, `Action::Scene`, `Action::Mute`, `Action::Panic`, `Action::SaveClip`, and `Action::Marker` never check it, and `Recorder::start_at` (`rs/moq-studio/src/record.rs:260-315`) never checks whether `Recorder::close` (`record.rs:337-345`) already ran.
   - Trigger: Switch or rename a show while not recording. `engine.recorder.close()` and `engine.recorder.done()` see `session == None` and return immediately; a `Record` hotkey firing on the background thread during `shutdown(&engine)` starts a brand-new recording + `.mp4.unfinished` lock in the directory being renamed (`show::rename` fails or collides with the old show name), while `Scene`/`Mute`/`Panic` hotkeys mutate `engine.state` after `engine.save()` already ran, silently dropping edits.
2. **Off-air encoder preflight (`Ready::new` -> `probe::probe`) holds cloned `wgpu::Device`/`Queue` past `Engine::release()` on both quit and show switch**:
   - `Ready::new` (`rs/moq-studio/src/ui/live.rs:108-131`, spawned off air by `Panels::follow_ready` at `ui/live.rs:391-447`) spawns a detached `"task"` OS thread (`rs/moq-studio/src/task.rs:20-28`) running `probe::probe(gpu, &canvases)` (`rs/moq-studio/src/probe.rs:106-112, 219-280`), which clones `gpu: engine::Gpu` directly (without `Arc<Engine>`) and spawns scoped worker threads submitting GPU copies and hardware encodes for up to `BURST = 15` frames.
   - Trigger: Open a show with a relay set (or edit canvas/relay) and quit (`Events::exiting` at `main.rs:786-800`, which drops `Window` without calling `Studio::release`) or switch shows (`Window::leave`) while the background check is running. Dropping `Ready` drops only the `mpsc::Receiver` — `"task"` keeps running GPU/encoder work uncancellable while `Engine::release()` sees `Arc::strong_count(&engine) == 1` and returns immediately, racing `wgpu::Device` destruction on `main()` exit and contending for hardware encode sessions with the next show on `Window::leave`.

Implementation steps:

1. **Release `Studio` before `shutdown(&engine)` in `Window::leave` (`rs/moq-studio/src/main.rs`)**:
   - In `Window::leave` (`main.rs:614-656`), after `ready` succeeds and `studio.save(storage)` finishes, extract `path` and `recordings` from `engine` and call `studio.release(&self.render)` *before* `shutdown(&engine, &self.opener.runtime)` (dropping `Hotkeys`, `Ready`, and `Measuring._stop` before saving/stopping/renaming).
2. **Guard all mutating/spawning `Controls` entry points on `closing` and seal `Recorder::close()` (`rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/hotkeys.rs`, `rs/moq-studio/src/record.rs`)**:
   - Reject `Controls::fire` (`controls.rs:395`) and `Controls::press` (`controls.rs:742`) immediately with `"the show is closing"` whenever `self.closing.load(Ordering::Acquire)` is true, and guard the hotkey thread's direct `Action::Scene` arm (`hotkeys.rs:464-468`, calling `controls::take`) with the same `closing` check (e.g. a `Controls::take(&self, state, name)` method or `controls.closing()` check reporting `Err("the show is closing")`).
   - In `Recorder` (`record.rs:260-345`), store a permanent `closed: bool` flag protected by `self.session.lock()`: set it in `Recorder::close()` (even when `session` is `None`) and fail `Recorder::start_at()` with `"the studio is closing"` once `closed` is set.
3. **Make off-air `probe::probe` cancellable and tie its lifetime to `Engine::release()` (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/probe.rs`, `rs/moq-studio/src/ui/live.rs`)**:
   - Add `pub fn is_stopped(&self) -> bool { *self.stopped.borrow() }` on `Engine` (if not already added by [Cancel in-flight go-live on stop, guarantee unwatch on close, and block post-stop relay follows](/quest/m0/resilience/live-shutdown-and-go-live-cancellation.md)).
   - Add a cancellation predicate/flag (`probe::probe_cancellable(gpu, canvases, cancel)` — keeping `probe::probe(gpu, canvases)` delegating with a never-cancelled flag so `probe::first_canvas` at `probe.rs:72-73`, which has neither a `Ready` nor an `Engine`, stays unchanged) checked in `Lane::open` and between frames in `probe::time`'s burst loop, wired in `Ready::new` to both a `Ready::drop` `Arc<AtomicBool>` and `engine.is_stopped()`.
   - Keep an `Arc<Engine>` clone inside `Ready::new`'s probe task (dropped after `probe::probe_cancellable` returns and its scoped worker threads join) so `Engine::release()` waits for the cancelled probe to release `wgpu::Device` on quit (`Events::exiting`, headless exit) immediately, and automatically on show switches once [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) adds `Engine::release()` to `Window::leave` (currently `main.rs:642` only calls `drop(engine)`).
4. **Tests**:
   - Unit test: call `Controls::reserve_close()` and verify `Controls::fire`, `Controls::press`, and the hotkey thread's `Action::Scene` path (`hotkeys.rs:464-468`) refuse `Action::Record`, `Action::Scene`, `Action::Mute`, `Action::Panic`, `Action::SaveClip`, and `Action::Marker`; verify `Recorder::start()` fails after `Recorder::close()` even when no recording was active.
   - Unit test: start `probe::probe_cancellable` mid-burst and simulate quitting (`engine.stop()` + `engine.release()` without calling `Studio::release`), verifying the probe cancels promptly without completing all `BURST` frames and `Engine::release()` waits until the probe drops `Gpu` and `Arc<Engine>`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - adds `Engine::release()` to `Window::leave`
- [Cancel in-flight go-live on stop, guarantee unwatch on close, and block post-stop relay follows](/quest/m0/resilience/live-shutdown-and-go-live-cancellation.md) - sibling teardown race fixes in `controls.rs` and `ui/live.rs`
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - simplifies `record.rs` while keeping `Recorder::start` / `close`
