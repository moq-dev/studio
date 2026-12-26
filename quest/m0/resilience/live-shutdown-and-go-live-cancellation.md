# [M] Cancel in-flight go-live on stop, guarantee unwatch on close, and block post-stop relay follows

## Goal

Stopping or closing an `Engine` cancels any in-flight `Controls::go_live`
(both `Controls::probed` and `air::dial`, and without holding strong
`Arc<Controls>` across `following.lock()` or OS credential-store lookups),
prevents `Engine::go_live` / `Engine::lift` from opening encoders, announcing
broadcasts, or installing `Slot::Live` after `Engine::stop`, ensures
`Engine::close` always runs `Engine::unwatch` on its own bounded timeout and
`Air::drop` aborts live audio/relay handles if `end_stream` is dropped on
shutdown timeout, and prevents detached `"follow"` threads (both newly spawned
during close/quit and already-running keyring lookups) from holding
`Arc<Engine>` past `Engine::release` without breaking `following` ordering or
stranding a show whose close is refused.

Non-goals: partial-init `LiftScope` rollback inside `Engine::lift` and the
`GoingGuard` panic unwind guard on `"go live"` (owned by
[Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard](/quest/m0/resilience/lift-rollback-and-go-live-guard.md)),
adding future-cancellation state machines for `Engine::end_stream` while
keeping the engine alive (already rejected in that quest), multi-relay
failover bandwidth allocation (owned by
[Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md)),
or `vcam` / `App::Opening` shutdown (owned by
[Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md)).

## Plan

Why this matters:

1. **Uncancellable `go_live` (`DIAL = 15s`, `PROBED = 10s`, and blocking keyring reads) hangs quit and leaks `Arc<Engine>` past `Engine::release`**:
   - `Controls::go_live` (`rs/moq-studio/src/controls.rs:465-516`) spawns a detached `"go live"` OS thread holding a strong `Arc<Controls>` -> `Arc<Engine>`. It blocks on `controls.following.lock()`, runs `controls.catch_up(&stream, waiting)` (reading the OS credential store and room key), awaits `controls.probed()` (`controls.rs:539-546`, bounded at `PROBED = 10s`), calls `stream.destination(Switched::default())` (`rs/moq-studio/src/stream.rs:568`, reading the OS credential store again), and then awaits `controls.engine.go_live(destination)` -> `Engine::lift` -> `air::dial(&connections, &links)` (`rs/moq-studio/src/engine/air.rs:365, 738-785`, bounded at `DIAL = 15s`). None of these select on `engine.stopped` or release `Arc<Controls>` while blocked on the keyring.
   - Trigger: Press Go Live while a keyring unlock prompt is open, while an encoder probe is active, or against an unreachable/blackholed relay, then close the window 1s later. `Engine::close` (`rs/moq-studio/src/engine.rs:1528-1563`) waits in `on_air.wait_for(|o| !matches!(o, Starting | Ending))` until its outer `CLOSE = 3s` timeout fires — **skipping `self.unwatch().await`** — and `quit()` -> `Engine::release()` (`main.rs:282-287`, `engine.rs:1565-1575`) times out for another 3s while `"go live"` still holds `Arc<Engine>` (`wgpu::Device`) during process teardown.
2. **Post-`stop()` TOCTOU announces dead broadcast and installs `Slot::Live` on a stopped engine**:
   - Inside `Engine::lift` (`rs/moq-studio/src/engine/air.rs:354-525`), `self.stopped` is never checked after `dial()` returns, before `renditions.open(canvas)` (`air.rs:406`), or before `publication.announce()` (`air.rs:422`); only `handoff.closed` is checked at `air.rs:510`.
   - Worse, if `Engine::stop()` closes `handoff` right after line 519 (`handoff.start = Some(lines)`) and before `Engine::go_live` re-acquires `self.air.lock()` (`air.rs:340-351`), `go_live` unconditionally installs `Slot::Live(Box::new(air))` on a stopped engine whose `Engine::close()` may have already timed out, leaving `Air`, its `audio`/`forward` tasks, and relay sessions open.
3. **`Engine::close` shares one `CLOSE = 3s` timeout across `sources`, `end_stream`, and `unwatch`, and `Air::drop` leaves `audio`/`connections` live**:
   - `Engine::close` (`rs/moq-studio/src/engine.rs:1528-1563`) wraps `tokio::join!(sources, relays)` — where `relays` runs `wait_for(on_air)` + `self.end_stream().await` + `self.unwatch().await` — in one `kio::clock::timeout(CLOSE, ...)`. While `moq_net::Session::close` already enforces `CLOSE_TIMEOUT = 1s` (`moq/rs/moq-net/src/session.rs:18, 410-433`), a slow hardware encoder join in `Engine::land` (`ended.join()`, `air.rs:600-608`) or a slow transition wait can still hit the outer `3s` timeout, skipping `self.unwatch().await` entirely and dropping `Air` inside `end_stream`.
   - `Air::drop` (`air.rs:113-122`) only drops `audio_stop`/`forward_stop` and aborts `self.forward`; it does not abort `self.audio` or `self.connections`, leaving `air.audio` orphaned on the runtime and live relay sessions unclosed if `Air` is ever dropped before `land()` finishes.
4. **Detached `"follow"` OS threads spawned during/after close/quit — or blocked in the OS credential store — leak `Arc<Engine>`**:
   - On close or quit (`main.rs:412-418, 614-627`, `control/headless.rs:75`), `Studio::flush_settings` (`rs/moq-studio/src/ui/live.rs:1247-1275`) calls `follow_stream_save()` (`ui/live.rs:1118-1200`) -> `controls.set_stream(...)` (`ui/live.rs:1179`) -> `controls.follow_saved_relays()` (`controls.rs:581-607, 711-726`), spawning a detached `"follow"` OS thread holding `Arc<Controls>` -> `Arc<Engine>` right before `shutdown(&engine)`.
   - Finishing `Controls::go_live` (`controls.rs:506`) and `Controls::end_stream` (`controls.rs:735`) also unconditionally call `follow_saved_relays()` after shutdown started.
   - Even an already-running `"follow"` thread started at show open (`rs/moq-studio/src/ui.rs:301`) holds a strong `Arc<Controls>` -> `Arc<Engine>` while blocked on the OS credential store (`show::follow` -> `stream.relays()`) or reading the room key (`Joining::connect`), so closing the window while a keyring unlock prompt is showing blocks `Engine::release()` for its full 3s and exits with `wgpu::Device` still held.

Implementation steps:

1. **Expose `Engine::is_stopped()` and `Engine::stopped_changes()` (`rs/moq-studio/src/engine.rs`)**:
   - Return `*self.stopped.borrow()` and `self.stopped.subscribe()` so `air` and `controls` can race shutdown cleanly without polling.
2. **Make `"go live"`, `Controls::probed`, and `Engine::go_live` / `Engine::lift` stop-aware and weak across keyring I/O (`rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/engine/air.rs`)**:
   - In `Controls::go_live` (`controls.rs:465-516`), apply the same `(Weak<Controls>, Arc<Mutex<()>>, tokio::runtime::Handle)` pattern as step 4: do not hold a strong `Arc<Controls>` while waiting on `following.lock()`, resolving relays/room in `catch_up`, or calling `stream.destination(Switched::default())` (`stream.rs:568`). Upgrade `Weak<Controls>` briefly to check `!closing && !engine.is_stopped()` and snapshot `stream`, drop the strong `Arc` across all blocking credential/room-key I/O, and re-upgrade (checking `!closing && !engine.is_stopped()`, restoring `rewatch` if `waiting && closing` before releasing `_following`) before calling `engine.watch` / `engine.join`, awaiting `probed()`, and calling `engine.go_live(destination)`. Ensure the `going` / `probes.starting` reset runs via `Weak::upgrade` when exiting or unwinding so quitting during a blocked keyring prompt lets `Engine::release()` succeed immediately.
   - In `Controls::probed` (`controls.rs:539-546`), `tokio::select!` against `stopped.wait_for(|s| *s)` so an in-flight go-live waiting on an encoder probe exits immediately on shutdown instead of waiting `PROBED = 10s`.
   - In `air::dial` (`air.rs:738-785`), pass a `stopped` watch receiver and `tokio::select!` (`biased;`) on `stopped.wait_for(|s| *s)` so quitting while dialing an unreachable relay aborts `dial()` immediately instead of waiting `DIAL = 15s`.
   - Inside `Engine::lift`, check `self.is_stopped()` before `renditions.open(canvas)` and before `publication.announce()` so a stopped engine never opens hardware encoders or announces a dead broadcast on relays.
   - Inside `Engine::go_live` (`air.rs:340-351`), check `self.is_stopped()` under `self.air.lock()` before installing `Slot::Live`: if stopped raced `lift()`, set `Slot::Off`, drop the lock, tear down `air` cleanly (closing/aborting `connections`, stopping `audio`/`forward`, and removing `audio_track` grant), and return `Err("the studio is quitting")`.
3. **Guarantee `Engine::unwatch` and `Air::drop` cleanup on shutdown timeout (`rs/moq-studio/src/engine/air.rs`, `rs/moq-studio/src/engine.rs`)**:
   - In `Air::drop` (`air.rs:113-122`), also abort `self.audio` and abort every `connection` in `self.connections` (`connection.abort(moq_net::Error::Stream(moq_net::StreamError::Cancel))`, a no-op if `air::close` already drained/stopped them).
   - Keep `air::close` and `Engine::end_stream` unchanged (leaving `CLOSE` and `moq_net::Session::close`'s 1s drain untouched), and in `Engine::close` (`engine.rs:1528-1563`) move `self.unwatch().await` outside the `tokio::join!(sources, end_stream)` `CLOSE` timeout into its own bounded timeout (e.g. `1s`) right after it so even if a slow encoder join or source teardown hits `CLOSE`, watching sessions and clients are always closed.
4. **Block post-close/post-stop `"follow"` spawns, drop `Arc<Controls>` during blocking credential I/O without breaking `following` order or `rewatch`, and preserve refused `Window::leave` recovery (`rs/moq-studio/src/controls.rs`, `rs/moq-studio/src/show.rs`, `rs/moq-studio/src/ui/live.rs`, `rs/moq-studio/src/main.rs`)**:
   - In `Controls::follow_saved_relays` (`controls.rs:711-726`), bail out before spawning if `self.closing.load(Ordering::Acquire) || self.engine.is_stopped()`.
   - Change `Controls::following` (`controls.rs:290`) from `Mutex<()>` to `Arc<Mutex<()>>`, and pass only `(Weak<Controls>, Arc<Mutex<()>>, tokio::runtime::Handle)` into the `"follow"` thread (never a strong `Arc<Controls>` across lock waits or I/O):
     - Acquire `_following = following.lock().unwrap()` and hold it across the entire follow (including blocking I/O), preserving strict serialization across overlapping saves (`the_first_follow_never_lands_after_a_save` at `engine.rs:6584`), keeping `refollowing()` (`controls.rs:693`) accurate via `self.following.try_lock().is_err()`, and letting `Controls::go_live` wait for an in-flight follow as today.
     - Upgrade `Weak<Controls>` briefly to check `!closing && !engine.is_stopped() && !going && on_air == Off` (returning early if not), call `let (stream, waiting) = controls.snapshot()`, and drop the strong `Arc<Controls>` before performing blocking credential-store I/O (extracting the credential/relay-setup half of `show::follow` at `show.rs:621-642` so it requires only `&Stream`).
     - Re-upgrade `Weak<Controls>` after relay resolution: if `None` or `engine.is_stopped()`, return immediately without touching `engine`. If `controls.closing.load(Ordering::Acquire)` is set (which `Window::leave` can still undo via `release_close()` if `engine.save()` fails), restore `if waiting { controls.rewatch.store(true, Ordering::Release); }` before releasing `_following` and return without touching `engine`. Otherwise, if `engine.on_air() == OnAir::Off` (note: do **not** discard on `controls.going()`, because `"go live"` is waiting on `_following` for this follow to land), call `engine.watch(&relays)` and set `rewatch = true` if any relay failed; if an already-snapshotted `waiting == true` is ever discarded while the show is still open (e.g. `on_air != Off`), restore `controls.rewatch.store(true, Ordering::Release)` before releasing `_following` so the saved relays are never lost.
     - Apply the same drop-strong-`Arc`-across-blocking-I/O pattern to `join_room` around `Joining::connect` (still holding `_following`, after calling `left.leave()` while upgraded, and re-checking `!closing && !engine.is_stopped()` on re-upgrade before calling `engine.join` and updating `joined`).
   - In `Panels::flush_settings` (`ui/live.rs:1247-1275`), record deferred `follow_saved_relays` / `review.shelve` work during a closing flush instead of firing it immediately inside `follow_stream_save`: on process exit (`Window::save` when `closed || exiting` and `control/headless.rs:75`), discard the deferred work; on `Window::leave` (`main.rs:614-627`), if *any* step keeps the show open (including a partial `flush_settings` failure where Destinations saved before Guests failed, or a refused `reserve_close` / `engine.save()`), run the deferred follow and REVIEW re-shelve — and after `release_close()` unconditionally call `controls.follow_saved_relays()` in case an in-flight opening follow restored `rewatch` while `closing` was set — on the error path before returning so the show is never stranded on stale relays or a stale recordings folder.
5. **Tests**:
   - Integration test: start `go_live` against a blackholed UDP address (`DIAL = 15s`), call `engine.stop()` + `engine.close()` + `engine.release()` after ~50ms, and assert shutdown + `release()` complete well under `CLOSE` with `on_air == OnAir::Off` and `unwatch()` completed.
   - Integration test: simulate `Engine::stop()` racing right after `handoff.start = Some(lines)` before `go_live` installs `Slot::Live`, verifying `go_live` returns `Err`, `on_air` settles at `OnAir::Off`, and no tasks/grants leak.
   - Unit test: press Go Live while a mock `Credentials` store blocks `following.lock()` / `catch_up` / `stream.destination()`, drop `Studio`/`Controls`, call `engine.stop()` + `engine.close()` + `engine.release()`, and verify `Engine::release()` completes immediately without waiting on the credential store.
   - Unit test: drop an `Air` directly (simulating a timed-out `end_stream` on shutdown) and verify `Air::drop` aborts `audio` and relay connections; verify `Engine::close` still runs `unwatch()` even when `sources` or `end_stream` hits `CLOSE`.
   - Unit tests: (a) call `Controls::follow_saved_relays()` after `reserve_close()` / `engine.stop()` verifying no thread spawns; (b) block a mock `Credentials` store inside an active `"follow"` thread, drop the `Studio`/`Controls`, and verify `Engine::release()` succeeds immediately without waiting on the credential store; (c) press Go Live while the first `"follow"` is blocked in a mock `Credentials` store, unblock the store, and verify broadcast sources still watch the saved relays (never dropped by `rewatch`); (d) save a second relay while the first `"follow"` is blocked in a mock `Credentials` store, verifying `refollowing()` stays `true` throughout and the second relay always lands last; (e) simulate a refused `Window::leave` (Destinations saved, Guests invalid or `engine.save()` fails mid-follow) and verify the show still runs its deferred relay follow / `follow_saved_relays()` and REVIEW re-shelve when it stays open.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard](/quest/m0/resilience/lift-rollback-and-go-live-guard.md) - sibling `engine/air.rs` and `controls.rs` rollback/unwind guards
- [Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md) - sibling dual-relay failover fix in `engine/air.rs`
- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - sibling shutdown drain fixes
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - trims `Composed`/`forward` inside `air.rs`
