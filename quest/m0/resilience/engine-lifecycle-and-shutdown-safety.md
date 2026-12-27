# [M] Unify Controls/Engine lifecycle state machine and fix shutdown races

## Goal

Replace the fragmented lifecycle locks and ad-hoc flags grown across `#477`,
`#511`, `#518`, `#523`, and `#544` with one explicit `Controls` lifecycle state
machine and RAII guards on `Engine::air` and test engines—eliminating the
`Slot::Starting`/`Slot::Ending` unwind/cancel brick, the `run_program` encoder
flush vs catalog-close shutdown race (`#505`), Tokio worker thread blocking in
`LiftScope::drop`, `Controls::closing` TOCTOU races, and `State::follow()`
rejecting undo-restored scenes (`#486`).

Non-goals: moving `Engine::state` onto an actor / `ArcSwap<UiSnapshot>` (owned
by [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)),
or simplifying local recording tracks (owned by
[Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md)).

## Plan

Five overlapping resilience PRs left lifecycle coordination spread across 10+
locks/atomics, overloading `Controls::going` as a closing mutex while leaving
four real concurrency/teardown bugs open:

1. **Unify `Controls` lifecycle into one `Mutex<Lifecycle>` (`rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/main.rs`)**:
   - Replace separate `going` / `closing` flags with one `Mutex<Lifecycle>`
     enum (`Open { idle | going } | Closing`), so a racing `go_live()` reports
     `"the show is closing"` rather than `"already going live"`,
     `controls.going()` never falsely reports `true` while closing, and
     `GoingGuard::drop` skips spawning a `"follow"` thread when
     `std::thread::panicking()`.
   - Serialize `Action::Record` (`controls.rs:338-351`) and
     `Controls::end_stream()` against `Lifecycle::Closing` so a hotkey cannot
     start a recording after `reserve_close()` + `engine.save()`.
   - In `Window::leave` (`main.rs:776-778`), claim `reserve_close()` (or block
     new `"follow"` spawns) *before* `studio.flush_settings()` so a settings
     flush cannot spawn a `"follow"` thread holding `Arc<Engine>` past
     `shutdown()` and stalling `previous.release().await`.
2. **Guard `Engine::air` with RAII & separate close budgets (`rs/moq-studio/src/engine/air.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Wrap `Slot::Starting` and `Slot::Ending` transitions in an RAII `AirGuard`
     so a panic or future cancellation across `self.lift(destination).await` or
     `self.take_down(air).await` always resets `air` to `Slot::Off` and clears
     `on_air_program` / `sampler` instead of permanently bricking Go Live and
     show switching.
   - Give `Engine::close()` separate time budgets for encoder/audio flush vs
     relay session tail close (`air::close`) so a slow encoder cannot exhaust
     the shared 3 s `CLOSE` timeout and cancel `land()` mid-flight.
3. **Fix `run_program` encoder-join vs `handoff.close()` shutdown race (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/engine/air.rs`, closes `#505`)**:
   - In `run_program` (`engine.rs:1558-1572`), stop dropping `_end` / marking
     `handoff.closed = true` *before* joining `retired` and active `air` video
     encoders. Either hand the `Ended` handles through `reply` (when present)
     or join `retired` + `air` encoders *before* closing `handoff`, so
     `take_down` / `land()` never finishes the broadcast catalog and closes
     relay sessions while encoders are still flushing their tail frames.
4. **Stop blocking Tokio workers on rollback without leaking open encode sessions (`rs/moq-studio/src/engine/air.rs`)**:
   - Make error/stop rollback in `lift` (including the unfed-encoder rollback
     loop at `air.rs:537-539`) an explicit `async` cleanup step that awaits
     `tokio::task::spawn_blocking` to join every encoder **before** `go_live`
     returns and before `Engine::air` returns to `Slot::Off`, preserving the
     `sessions.open() == 0` invariant (tested by
     `stopping_overtakes_a_go_live_at_any_stage`) and avoiding GPU encode
     session-cap collisions on immediate Go Live retries. Keep `LiftScope::drop`
     only as a fallback for panics and future cancellation.
5. **Fix `State::follow()` after remove + undo/re-add (`rs/moq-studio/src/engine.rs:257-278,416-421`)**:
   - When `State::adopt()` adds or restores a scene whose name was queued as
     `Some(None)` in `self.renamed`, reconcile/record the creation in `renamed`
     (or resolve `State::named()` against `self.collection` directly when the
     current collection already contains `name` and no later rename moved it)
     so hotkeys/palette never fail with `"no scene is called <name>"` before
     the UI frame's `snapshot()` drains `take_renames()`.
6. **True RAII test `EngineGuard` (`rs/moq-studio/src/engine.rs:3146-3155`)**:
   - Replace manual `async fn shutdown_engine` with a real RAII guard that
     closes `recorder` and tears down the engine even when a test panics.
7. **Validation**:
   - Add targeted unit/engine tests for: future-cancelled `go_live` leaving
     `air == Slot::Off`, concurrent `stop()` + `end_stream()` waiting for
     encoder flush before catalog finish (`#505`), `Action::Record` raced
     against `reserve_close()`, `Window::leave` not leaking `"follow"` threads,
     and `State::named()` succeeding immediately after remove + undo without an
     intervening `take_renames()`.
   - `just ci` and `just render-sw` pass.

## Closes

- [#505](https://github.com/moq-dev/studio/issues/505)

## Related

- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - touches `engine.rs` / `engine/air.rs`
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - future `m1` actor rewrite of `Engine::state`
