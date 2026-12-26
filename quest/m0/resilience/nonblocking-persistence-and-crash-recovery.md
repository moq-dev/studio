# [S] Move blocking grant/guest disk I/O off render, UI, and async locks and fsync room.guests.toml

## Goal

Neither the `program` render thread (`Engine::sync`), the UI thread
(`Panels::guest_action`), nor async Tokio worker tasks (`guests::run`) perform
blocking filesystem I/O (`flock`, temp-file writes, `fsync`) while holding
`engine.state.lock()` or block on another thread's `portal.toml` /
`room.guests.toml` disk write via `Grants::owners` or `Room::participants`,
and `room.guests.toml` writes durably sync file contents and parent directory
metadata before/after atomic rename so power loss cannot wipe guest bans
(`removed`/`generation`) or corrupt the room config.

Non-goals: changing `show.toml` / `show.history.toml` storage (owned by
[Simplify show storage to atomic show.toml and in-memory undo](/quest/m0/prune/simplify-show-storage.md))
or decoupling `Engine::state` into an actor (owned by
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)).

## Plan

Why this matters:

1. **Blocking `flock` + `fsync` on the `program` render thread under `engine.state.lock()` and `Grants::owners`**:
   - `Engine::run_program` (`rs/moq-studio/src/engine.rs:1934-2000`) acquires `self.state.lock()` and calls `self.sync(state)` (`engine.rs:1684-1708`) -> `state.sources.sync(&state.collection)` -> `Sources::forget_grants` (`rs/moq-scene/src/source.rs:519-546`) -> `Grants::forget` / `Grants::retain` (`rs/moq-scene/src/grant.rs:67-86`).
   - `Grants::change` (`rs/moq-scene/src/grant.rs:99-148`) acquires a blocking exclusive `flock` on `portal.lock` (`file.lock()`), reads `portal.toml`, writes a `NamedTempFile`, calls `file.sync_all()`, renames (`persist`), and calls `dir.sync_all()` — all synchronously on the `program` thread while holding `engine.state.lock()`, stalling both live video frames and the UI thread on slow disks or when another Studio holds `portal.lock`.
   - In addition, `Claim::set` (`rs/moq-scene/src/grant.rs:198-208`) holds the same `self.grants.owners` mutex across `flock`, write, and `fsync`, so a capture source updating a portal token blocks `Grants::retain` / `Grants::forget` on the `program` thread even if `retain`/`forget` offload their own disk work.
2. **Blocking disk I/O under `room.participants.lock()`, `engine.state.lock()`, and the UI thread stalls `program`, UI, and async workers**:
   - `Engine::run_program` (`engine.rs:1934-2000`, holding `engine.state.lock()`) -> `Engine::sync` (`engine.rs:1684`) -> `Engine::pick_audio` (`engine.rs:1709`) -> `Feeds::sync` (`rs/moq-studio/src/feed.rs:100-101`) -> `Room::renewed` (`rs/moq-studio/src/guests.rs:569`) acquires `room.participants.lock()`.
   - Meanwhile `Room::invite` (`guests.rs:417`, called directly from `Panels::guest_action` on the UI thread at `rs/moq-studio/src/ui/add.rs:1115`), `Room::stop_renewing` (`guests.rs:470`, called directly from `Panels::guest_action` at `ui/add.rs:1153`), and `guests::run` -> `appear` (`guests.rs:837-904, 964-1007`, on a Tokio worker while also holding `engine.state.lock()`) call `Room::change` (`guests.rs:355-372`) -> `save_removals` (`guests.rs:374-389`) -> `guests::replace` (`guests.rs:164-174`), performing synchronous temp-file write and rename while holding `room.participants.lock()`. Adding durable `fsync` extends that hold and would freeze the UI thread on slow/busy disks unless `guests::replace` is serialized outside `room.participants.lock()` and `engine.state.lock()` and dispatched off the UI thread.
3. **Missing `fsync` in `guests::replace` risks wiping guest bans or bricking room load on power loss**:
   - Unlike `autosave::write_file` (`rs/moq-studio/src/autosave.rs:631-639`) and `grant.rs:145-175`, `guests::replace` (`rs/moq-studio/src/guests.rs:164-174`) calls `write_all` + `file.persist(path)` without calling `file.as_file().sync_all()` or syncing the parent directory.
   - On a crash or power loss right after `stop_renewing` or `invite`, filesystems with delayed allocation can leave a 0-byte `room.guests.toml` — which `Room::remember` (`guests.rs:326-343`) parses as `Removals::default()`, **silently clearing every `removed` ban and resetting `generation` to 0 so kicked guests regain token renewals** — or a partial TOML file that causes `Config::load` to permanently fail joining the guest room until manually deleted.

Design rationale for `Grants` persistence: route every `portal.toml` mutation (`Forget`, `Retain`, and `Claim::set`) through a single lazy-spawned, ordered per-`Grants` writer thread (never Tokio's `spawn_blocking` pool, which `Runtime::drop` blocks on per `rs/moq-studio/src/task.rs:14-16`, and not deferred to `m1`'s actor refactor because `Sources::sync` and `Claim::set` still run synchronously on live paths). Keeping all mutations in one FIFO queue while releasing `owners` before any disk I/O prevents both render-thread stalls and `pick_again` / `Claim::get` / `Claim::set` races.

Implementation steps:

1. **Serialize all `portal.toml` writes through a lazy ordered per-`Grants` writer outside `owners` (`rs/moq-scene/src/grant.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Keep `owners` strictly in-memory (`next`, `claims`, pending write queue + monotonic sequence counter `seq`, and failed-removal retry/masking state), **never held across any `flock` or filesystem I/O**. Because `Grants` is `Clone` (each `Claim` holds a clone), store the shared state and lazy writer `JoinHandle` in an `Arc<Inner>` whose `Drop` closes the queue and joins the writer thread once the last `Grants`/`Claim` handle drops.
   - Lazily spawn the single per-`Grants` writer thread on the first queued write op (so shows without portal captures and read-only `Claim::get` calls spawn no thread), draining queued ops in strict FIFO order via `Grants::change`, advancing `done_seq`, and notifying a condvar after each op completes.
   - Retry failed async removals without deleting newer grants: if a queued `Forget(name)` or `Retain(keep)` fails on disk (e.g. transient `ENOSPC`), log with `tracing::warn!` (matching `Sources::forget_grants`), record the unpersisted removal in `owners` (masking removed sources from `Claim::get` so `Sources::pick_again` never reopens a stale token — cleared once persisted or replaced by a newer `Claim::set(Some(_))`), and re-attempt pending failed removals on the next write op and on `flush()` / final drop; when retrying a failed `Retain`, rebuild its `keep` set from the current `owners.claims` (or skip any source claimed after it was queued) so a newly added picked source is never erased by an older failed `Retain`.
   - `Grants::forget(name)` and `Grants::retain(keep)`: lock `owners`, update `owners.claims`, enqueue `Op::Forget(name)` / `Op::Retain(keep)`, notify the worker, and return immediately without touching disk.
   - `Claim::set(&self, grant)` (`grant.rs:198-208`): lock `owners`, check `owners.claims.get(&self.source) == Some(&self.generation)` (returning `Ok(())` immediately if superseded), enqueue `Op::Set { source, generation, grant, reply }` on the **same** FIFO queue, **drop `owners`**, and await `reply` on the source thread (preserving `Claim::set`'s `Result<(), Error>` return and ensuring a `Forget` queued before a new `claim` always runs on disk before the new claim's `Set`). Inside the worker, re-verify the generation before writing so a `Forget` queued after `Set` cannot be undone.
   - Expose `Grants::flush(&self)` (and an async wait or `std::thread` + `oneshot` waiter — never Tokio's `spawn_blocking` pool, which `Runtime::drop` blocks on per `rs/moq-studio/src/task.rs:12-16` — returning immediately when `done_seq == seq` and no failed removal is pending): call `grants.flush()` before reading/renaming in `Claim::get(&self)` (`grant.rs:186-195`) and `Grants::rename(&self, to)` (`grant.rs:88-96`), **and** await its non-`spawn_blocking` flush inside `Engine::close` (`rs/moq-studio/src/engine.rs:1528-1563`, bounded within `Engine::close`'s timeout) so queued forgets from the closing show land on disk before `Window::leave` runs `show::rename` -> `engine::move_grants` (`engine.rs:3482-3490`, which constructs a fresh `Grants` instance). In `Claim::get()`, if `owners` still marks `self.source` as unpersisted-forgotten after flushing, return `Ok(None)`.
2. **Make `guests::replace` durable with `autosave::write_file` (`rs/moq-studio/src/guests.rs`)**:
   - Replace the unsynced `NamedTempFile` + `persist` in `guests::replace` (`guests.rs:164-174`) with `crate::autosave::write_file(path, text)` (which writes to a sibling temp file, calls `file.sync_all()`, atomically renames, and syncs the parent directory).
3. **Serialize `room.guests.toml` writes outside `room.participants.lock()`, `engine.state.lock()`, and the UI thread (`rs/moq-studio/src/guests.rs`, `rs/moq-studio/src/ui/add.rs`)**:
   - Separate disk serialization (`persist: Mutex<()>` held by `Room::leave` and write callers, never by `Room::renewed` / `Room::participants` readers) from the short-lived `room.participants.lock()` state lock: acquire `persist`, check `!self.left` and build the candidate `Removals` snapshot under `participants`, drop `participants`, write `room.guests.toml` durably, and commit the in-memory change under `participants` once the write succeeds (preserving `Room::leave`'s guarantee that no write lands after `leave()` returns while never stalling `Feeds::sync` / `program`).
   - In `Panels::guest_action` (`rs/moq-studio/src/ui/add.rs:1108-1166`), dispatch `room.invite(&name)` (`Guest::Invite` / `Guest::Link`) and `room.stop_renewing(&name)` (`Guest::Remove`) on a background `task::Task` (requesting a repaint on completion and deduplicating per `(guest, action)` so an in-flight `Invite` never swallows a `Remove`), applying the resulting UI updates (`self.show` / `self.guest.clear` / `self.fail` for invite/link, and `room.take_off` + `state.commit` + `self.report` for remove) when the task finishes so durable `fsync` never blocks the window thread; on show close or quit (`flush_settings` before `engine.save()`), wait bounded for any pending guest write tasks to finish and apply their `take_off` + `commit` so quitting immediately after clicking Remove neither drops the ban nor leaves the guest in saved scenes.
   - In `guests::run` (`guests.rs:837-904, 964-1007`, omit if [Delete Keep out of the way, Slots, Roles, and Auto-reflow](/quest/m0/prune/drop-smart-layout.md) has already removed `appear`), never hold `engine.state.lock()` across `room.guests.toml` disk I/O or commit a pre-unlock draft: check eligibility under `engine.state.lock()`, drop `engine.state.lock()` while persisting the `appeared = true` latch on `spawn_blocking`, then re-acquire `engine.state.lock()`, re-verify the guest was not removed (`!removed`) and re-check the current program scene / `tiled` / `tile` / `place`, build a **fresh** `draft` from the current `state.collection()`, and commit it (rolling back `appeared = false` off the lock if the re-check or commit fails).
4. **Tests**:
   - In `rs/moq-scene/src/grant.rs`:
     - Verify `Grants::retain` / `Grants::forget` returns immediately while another handle holds `portal.lock` exclusively, and persists the update once the lock is released and before a separate `Grants::new(...).rename(...)` (mirroring `engine::move_grants` after `Grants::flush`) runs.
     - Verify `Grants::retain` returns immediately while another thread's `Claim::set` is blocked on `portal.lock` (proving `owners` is not held across disk I/O).
     - Verify `forget` -> new `claim` -> `Claim::get` / `Claim::set` while the writer is stalled on `portal.lock`: `Claim::get` waits for the queued `forget` and observes `None` (never returning the stale token), and a subsequent `Claim::set(Some(new))` is never erased by the older `forget`.
     - Verify that when a queued `forget` fails to persist on disk (e.g. read-only directory while `portal.toml` remains readable), a subsequent `Claim::get` returns `Ok(None)`, and once the directory becomes writable again, the next op or `flush()` retries and removes the stale entry on disk.
   - In `rs/moq-studio/src/guests.rs` / `ui/add.rs`:
     - Verify `guests::replace` writes durably via atomic rename without leaving temp files and preserves `removed` / `generation` round-trips.
     - Verify `Room::renewed()` / `Room::participants()` is not blocked while a `Room::stop_renewing` / `Room::invite` disk write is in flight, and `Panels::guest_action` does not block the UI thread while persisting.
     - If `appear` is still present, verify that removing a guest while `appear`'s latch write runs with `engine.state` unlocked does not commit a stale draft placing the removed guest on program.

Validation: `just ci` passes.

## Related

- [Simplify show storage to atomic show.toml and in-memory undo](/quest/m0/prune/simplify-show-storage.md) - simplifies `autosave.rs` while keeping `autosave::write_file`
- [Delete Keep out of the way, Slots, Roles, and Auto-reflow](/quest/m0/prune/drop-smart-layout.md) - removes `appear` auto-placement while keeping `Room::invite` / `stop_renewing` persistence
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - future `Engine::state` lock redesign
