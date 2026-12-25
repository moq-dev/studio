# [S] Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks

## Goal

Production `Engine` teardown waits for closing virtual camera (`vcam`) threads
during `Engine::stop` without blocking `Camera::drop` on UI or program ticks,
tears down dead virtual camera nodes immediately on callback error instead of
leaving zombie system cameras, cleanly drains and shuts down an `Engine` if
the app exits mid-`App::Opening` (including macOS menu quit), and calls
`Engine::release()` across show switches (`Window::leave`).

Non-goals: refactoring `Engine::state` into an actor (owned by
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)),
deduplicating test teardown in `shots.rs`/`engine.rs` (owned by
[Deduplicate shutdown and enforce Engine::release() in all tests](/quest/m0/dev-quality/raii-engine-teardown.md)),
adding `Drop` on `browser::Helper` (`Engine::stop` already calls
`browser.stop()` joining `reader` at `engine.rs:1545-1552` and
`browser/run.rs:293-298`), touching `publish::Sessions`/`Reclaim` (removed by
[Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md)),
or macOS CoreMediaIO FFI safety (owned by
[Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, refined in `/quest-review`):
✅ keep `Camera::drop` non-blocking and wait on closing `vcam` threads only in
`Engine::stop`, wake `vcam::run` immediately on `shared.fail(...)`, and
transfer `App::Opening` teardown ownership to `Events::exiting` outside
`Task::spawn`'s `block_on` (rejected: blocking in `Camera::drop`, adding
redundant `browser::Helper` `Drop` that could block arbitrary threads, calling
`quit()` inside `Task::spawn`, or touching `Sessions`/`Reclaim` slated for
pruning).

Why this matters:

- `Camera::drop` (`rs/moq-studio/src/vcam.rs:235-244`) intentionally stays
  non-blocking because it runs on the UI thread (`ui/settings.rs:1764`) and on
  the program thread (`engine.rs:2168`), pushing `self.ended` onto `CLOSING`.
  However, `Engine::stop` never drains `state.cameras` or waits on `CLOSING`,
  so `vcam` threads holding `moq_video::render::readback::Pending` GPU handles
  can outlive `main()`. In addition, when a PipeWire or CoreMediaIO callback
  calls `shared.fail(...)` (`vcam/pipewire.rs:221-270`, `vcam/macos.rs:321`),
  `shared.wanted()` flips `false`, `Camera::offer` stops sending work, and
  `vcam::run` blocks indefinitely in `pending.recv()` without dropping the
  backend camera node (leaving a zombie camera advertised to apps).
- `Window::open` (`rs/moq-studio/src/main.rs:484-530`) spawns a detached
  `Task` thread running `runtime.block_on(...)` (`task.rs:24-27`), and
  `Events::exiting` (`main.rs:791-805`) only shuts down `self.started`.
  Closing the window or quitting from the macOS app menu (which sets only
  `exiting`, not `closed`) while `App::Opening` is running lets `main` return
  with the opening thread still constructing or holding an unstopped `Engine`
  (or misses an `Engine` already sitting in `Task`'s channel).
- `Window::leave` (`main.rs:638-643`) calls `shutdown(&engine)` without
  `engine.release()`, allowing leaked references to keep the prior show's GPU
  textures alive across show switches.

Implementation steps:

1. **Drain closing `vcam` threads in `Engine::stop` and tear down zombie nodes immediately (`rs/moq-studio/src/vcam.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Keep `Camera::drop` strictly non-blocking (preserving the `CLOSING` queue
     so toggling cameras in Settings or on the program thread never stalls UI
     or live frames).
   - Expose a bounded `vcam::drain_closing(timeout: Duration)` helper waiting
     on `Ended` handles in `CLOSING`, and inside `Engine::stop()` drop
     `state.cameras` (outside `state.lock()`) and call `vcam::drain_closing`
     before returning so `vcam` threads release GPU handles before `main()`
     exits.
   - Wake `vcam::run` when `shared.fail(...)` runs (for example by signalling
     its wakeup/channel or checking `shared.failed()` on wake) so `vcam::run`
     immediately drops its PipeWire/CMIO node, signals `Ended`, and exits
     instead of parking forever in `pending.recv()` as a zombie camera.
2. **Own `App::Opening` teardown in `Events::exiting` and call `release()` in `Window::leave` (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/control/headless.rs`)**:
   - Share the in-flight opening task handle (e.g. `Arc<Mutex<Option<OpeningTask>>>`)
     between `Window` and `Events` (mirroring `Started`), clearing it once
     `Window::start` registers `Started`.
   - In `Events::exiting` (and headless exit in `control/headless.rs`), if
     `self.started.take()` is `None` and an opening task is still present,
     wait for its result on the exiting thread (outside `runtime.block_on`,
     bounded at `CLOSE`) and call `quit(engine, &self.runtime)` if it
     returned `Ok((engine, _))` (also handling the case where the engine was
     already waiting in the channel).
   - In `Window::leave`, call `runtime.block_on(engine.release())` (logging a
     warning on timeout, matching `quit`) before opening the next show.
3. **Tests**:
   - Add unit tests covering: a `vcam` backend failure waking `vcam::run` and
     signalling `Ended` promptly without waiting on new frames;
     `vcam::drain_closing` waiting for dropped `Camera` threads while
     `Camera::drop` returns immediately; and exiting with an in-flight/ready
     `Opening` engine running `quit()` cleanly without nested `block_on`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Deduplicate shutdown and enforce Engine::release() in all tests](/quest/m0/dev-quality/raii-engine-teardown.md) - complements production shutdown fixes with test-suite teardown checks
- [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md) - fixes macOS CoreMediaIO listener UAF and extension concurrency
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - future actor ownership redesign
