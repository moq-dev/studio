# [S] Cancel in-flight go-live on stop, guarantee unwatch on close, and block post-stop relay follows

## Goal

Stopping or closing an `Engine` cancels any in-flight `Controls::probed` wait
or `air::dial`, prevents `Engine::go_live` / `Engine::lift` from opening
encoders, announcing broadcasts, or installing `Slot::Live` after
`Engine::stop`, ensures `Engine::close` always runs `Engine::unwatch` under
its own bounded timeout and `Air::drop` aborts live audio/relay handles if
`end_stream` is dropped on shutdown timeout, and stops
`Controls::follow_saved_relays` from spawning new follow threads once closing
or stopped.

Non-goals: partial-init `LiftScope` rollback inside `Engine::lift` and the
`GoingGuard` panic unwind guard on `"go live"` (owned by
[Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard](/quest/m0/resilience/lift-rollback-and-go-live-guard.md)),
multi-relay failover bandwidth allocation (owned by
[Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md)),
`vcam` / `App::Opening` shutdown (owned by
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)),
or `Weak<Controls>`-across-keyring-prompt dances and deferred `flush_settings`
rollback state machines (dropped as over-hardening; `Controls` follow threads
are replaced cleanly by structural lifecycle simplification).

## Plan

Why this matters:

1. **Uncancellable `go_live` (`DIAL = 15s`, `PROBED = 10s`) hangs quit and skips `unwatch()`**:
   - `Controls::probed()` (`rs/moq-studio/src/controls.rs:539-546`, `PROBED = 10s`)
     and `air::dial(&connections, &links)` (`rs/moq-studio/src/engine/air.rs:365, 738-785`, `DIAL = 15s`)
     never select on `engine.stopped`. Quitting while dialing an unreachable
     relay stalls `Engine::close` until its `CLOSE = 3s` timeout fires —
     skipping `self.unwatch().await` — and leaves `"go live"` holding
     `Arc<Engine>` (`wgpu::Device`) past `Engine::release()`.
2. **Post-`stop()` TOCTOU announces dead broadcast and installs `Slot::Live` on a stopped engine**:
   - Inside `Engine::lift` (`air.rs:354-525`), `self.stopped` is never checked
     before `renditions.open(canvas)` (`air.rs:406`) or `publication.announce()`
     (`air.rs:422`), and `Engine::go_live` (`air.rs:340-351`) installs
     `Slot::Live` without checking `is_stopped()`.
3. **`Engine::close` shares one `CLOSE = 3s` timeout across `sources`, `end_stream`, and `unwatch`, and `Air::drop` leaves `audio`/`connections` live**:
   - If a slow encoder join hits `CLOSE`, `Engine::close` (`engine.rs:1528-1563`)
     skips `self.unwatch().await` and drops `Air` inside `end_stream`, while
     `Air::drop` (`air.rs:113-122`) does not abort `self.audio` or
     `self.connections`.
4. **Post-close `"follow"` thread spawns (`controls.rs:711-726`)**:
   - `Controls::follow_saved_relays` spawns a detached `"follow"` thread even
     after `closing` or `engine.is_stopped()` is already set.

Implementation steps:

1. **Expose `Engine::is_stopped()` and `Engine::stopped_changes()` (`rs/moq-studio/src/engine.rs`)**:
   - Return `*self.stopped.borrow()` and `self.stopped.subscribe()` so `air`
     and `controls` can race shutdown cleanly without polling.
2. **Cancel `probed()` and `air::dial()` on stop and guard `Engine::lift` / `Engine::go_live` (`rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/engine/air.rs`)**:
   - In `Controls::probed`, `tokio::select!` against `stopped.wait_for(|s| *s)`
     so an in-flight go-live waiting on an encoder probe exits immediately on
     shutdown.
   - In `air::dial`, pass a `stopped` watch receiver and `tokio::select!`
     (`biased;`) on `stopped.wait_for(|s| *s)` so quitting while dialing an
     unreachable relay aborts immediately.
   - Inside `Engine::lift`, check `self.is_stopped()` before
     `renditions.open(canvas)` and `publication.announce()`.
   - Inside `Engine::go_live` (`air.rs:340-351`), check `self.is_stopped()`
     under `self.air.lock()` before installing `Slot::Live`: if stopped, set
     `Slot::Off`, tear down `air` cleanly, and return `Err("the studio is quitting")`.
3. **Guarantee `Engine::unwatch` and `Air::drop` cleanup (`rs/moq-studio/src/engine/air.rs`, `rs/moq-studio/src/engine.rs`)**:
   - In `Air::drop` (`air.rs:113-122`), abort `self.audio` and every
     `connection` in `self.connections`.
   - In `Engine::close` (`engine.rs:1528-1563`), move `self.unwatch().await`
     outside the `tokio::join!(sources, end_stream)` `CLOSE` timeout into its
     own bounded timeout (`1s`) right after it.
4. **Block post-close/post-stop `"follow"` spawns (`rs/moq-studio/src/controls.rs`)**:
   - In `Controls::follow_saved_relays` (`controls.rs:711-726`), return early
     before spawning if `self.closing.load(Ordering::Acquire) || self.engine.is_stopped()`.
5. **Tests**:
   - Integration test: start `go_live` against a blackholed UDP address, call
     `engine.stop()` + `engine.close()` + `engine.release()` after ~50 ms, and
     assert shutdown completes promptly with `on_air == OnAir::Off` and
     `unwatch()` completed.
   - Integration test: race `Engine::stop()` before `go_live` installs
     `Slot::Live`, asserting `go_live` returns `Err` and no tasks/grants leak.
   - Unit test: drop `Air` directly verifying `audio` and relay connections
     abort; verify `Controls::follow_saved_relays()` is a no-op once
     `reserve_close()` or `engine.stop()` has run.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard](/quest/m0/resilience/lift-rollback-and-go-live-guard.md) - sibling `engine/air.rs` and `controls.rs` rollback/unwind guards
- [Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md) - sibling dual-relay failover fix in `engine/air.rs`
- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - sibling shutdown drain fixes
