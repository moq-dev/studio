# [S] Seal browser::Helper on engine shutdown and bound CEF helper teardown

## Goal

Once `Engine::stop` closes `browser::Helper` (via a permanent `Helper::close`
that keeps public `Helper::stop` restartable as documented), no racing
`source-*` thread can spawn a new orphan CEF helper process or GPU-holding
`"browser-events"` thread behind shutdown, and `Instance::stop` bounds its
graceful wait before killing a wedged helper process group (synchronized
against reaping so a recycled process-group ID can never be signaled) so
missing `browser.host()` handles or a stalled CEF UI thread can never hang
Studio exit indefinitely.

Non-goals: adding a blocking `Drop` on `browser::Helper`, fixing CEF audio
packet channel bounds (owned by
[Fix CEF audio channel-count OOB read in browser helper](/quest/m0/resilience/cef-audio-bounds.md)),
or zero-copy ring buffering (owned by
[Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md)).

## Plan

Why this matters:

1. **`Helper::stop()` vs `Helper::instance()` teardown race spawns orphan CEF helper & GPU thread after `Engine::stop()`**:
   - `Engine::stop` (`rs/moq-studio/src/engine.rs:1512-1521`) calls `state.sources.stop()` (which only drops `Feed` handles, asynchronously signalling `source-*` threads) and immediately calls `browser.stop()` *before* `Engine::close` waits for `self.running` (`engine.rs:1534-1543`).
   - `Helper::stop` (`rs/moq-scene/src/browser/mod.rs:196-210`) is intentionally restartable ("The next page to start starts a new helper") and takes `self.running` (`Option<Arc<Instance>>`) without sealing `Helper` against later spawns.
   - Trigger: Open or reload a show with a browser source and quit/switch shows while the `source-<browser>` thread is entering `browser::run` -> `helper.instance()` (`rs/moq-scene/src/browser/run.rs:45, 73-83`) or winning the un-`biased` `tokio::select!` in `Driver::run` (`rs/moq-scene/src/source.rs:1029-1033`). The thread acquires `self.running` right after `Helper::stop` drops it, sees `None`, and calls `Instance::start(self)`.
   - Because `Instance::drop` (`browser/run.rs:306-310`) only queues `Command::Stop` and never joins `reader` or kills the child, and `"browser-events"` clones `Gpu::new(&helper.device, &helper.queue)` directly (`browser/run.rs:223-244`, not `Arc<Engine>`), `Engine::release()` succeeds immediately while an orphan CEF helper holds the browser profile lock (breaking the next Studio launch with `"another studio is using the browser profile"`) and a detached thread destroys `wgpu::Device` on process exit.
2. **Unbounded hang in `Instance::stop()` on missing `browser.host()` or stalled CEF shutdown**:
   - `Instance::stop` (`rs/moq-scene/src/browser/run.rs:293-299`) calls `reader.join()` with no timeout and no fallback kill; `"browser-events"` blocks indefinitely in `events.recv()` (`browser/run.rs:487-506`) and then in `Process::exited()` -> `waitid(Pid, EXITED | NOWAIT)` (`browser/run.rs:341-348`).
   - Inside the helper (`rs/moq-scene/src/browser/host.rs:318-352, 431-441`), when `Command::Stop` runs on CEF's UI thread, it collects `ids` from `PAGES` and calls `close(id)` -> `host(id, |host| host.close_browser(1))`. If `browser.host()` returns `None` for any page in `PAGES`, `close(id)` silently no-ops, leaving `PAGES` non-empty forever so `on_before_close` and `quit_message_loop()` never fire. Any CEF UI stall or hung `cef::shutdown()` likewise freezes `Engine::stop` -> `main.rs:shutdown` forever.

Implementation steps:

1. **Add permanent `Helper::close()` while keeping `Helper::stop()` restartable (`rs/moq-scene/src/browser/mod.rs`, `rs/moq-scene/src/browser/run.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Replace `running: Mutex<Option<Arc<Instance>>>` with a small state struct `{ instance: Option<Arc<Instance>>, closed: bool }`.
   - Keep `Helper::stop()` (`browser/mod.rs:196-210`) restartable as documented (taking and stopping `state.instance` without setting `state.closed`), and add `Helper::close(&self)` which sets `state.closed = true` and takes/stops `state.instance` under the lock.
   - In `Helper::instance()` (`browser/run.rs:73-83`), return `Err(Error::Browser("the studio is stopping".into()))` immediately if `state.closed` is true so no racing `source-*` thread can ever respawn a helper after `close()`.
   - Have `Engine::stop()` (`rs/moq-studio/src/engine.rs:1519`) call `browser.close()` instead of `browser.stop()`.
2. **Bias `Driver::run` toward cancellation (`rs/moq-scene/src/source.rs`)**:
   - Add `biased;` to `Driver::run`'s `tokio::select!` (`source.rs:1029-1033`) with `_ = status.wanted_changed(true) => return` first so a source already dropped during `Engine::stop` never enters `self.produce(...)`.
3. **Fix `browser.host() == None` hang on helper quit (`rs/moq-scene/src/browser/host.rs`)**:
   - In the `Command::Stop` UI-thread task (`host.rs:340-349`), check each `id` in `PAGES`: if `browser.host()` is `None`, remove `id` from `PAGES` immediately instead of leaving it behind, and call `quit_message_loop()` if `PAGES` is empty after processing all entries.
4. **Bound `Instance::stop()` graceful wait with a race-free kill (`rs/moq-scene/src/browser/run.rs`)**:
   - On every platform, send `Command::Stop` (`self.end()`) and wait on a condvar, signalled when `"browser-events"` finishes, up to a bounded grace period (`3s`, matching `Engine::CLOSE`), then kill as below. That thread copies each picture while CEF's paint callback waits, and today is the only one that kills, so a kill from `Instance::stop()` must also wait out a copy in progress.
   - On Unix, share a `ProcessGuard` (`Arc<Mutex<Option<Pid>>>`) between `Instance` and `Process`. Hold `ProcessGuard` only inside `Process::stop()` (across `kill_process_group` + `child.wait()` + clearing to `None`, never across `Process::exited()`'s blocking `waitid`) so killing and reaping are strictly mutually exclusive without deadlocking — preserving `Process`'s invariant (`browser/run.rs:330-332`) that `kill_process_group` can never signal a PID after `child.wait()` has reaped it.
   - On Unix, if the helper has not exited cleanly by the deadline, lock `ProcessGuard`, call `kill_process_group(pid, Signal::KILL)` **first** while `Some(pid)` is still unreaped, release `ProcessGuard`, then shut down a cloned events socket handle if needed so `"browser-events"` exits `recv`/`waitid` and reaps the child in `Process::stop()`, and join `reader`.
   - On Windows there is no process group, PID to recycle, or socket to shut down: the helper and every CEF process already run in the kill-on-close job object `Process` holds (`rs/moq-scene/src/browser/job.rs`). At the deadline call `Job::kill` through a shared handle, which can never name another process; it closes the helper's pipe ends, so `"browser-events"` leaves `recv` and reaps the child.
5. **Tests**:
   - Add a unit test verifying `Helper::instance()` returns `Err` once `Helper::close()` has been called (including under concurrent `close()` + `instance()` calls) while `Helper::stop()` remains restartable.
   - Add a unit test exercising `Instance::stop()` against a mock helper subprocess that ignores `Command::Stop`, verifying `Instance::stop()` kills the process group (the job object on Windows) after the grace deadline without racing reaping and joins `"browser-events"` instead of hanging forever.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Fix CEF audio channel-count OOB read in browser helper](/quest/m0/resilience/cef-audio-bounds.md) - sibling `browser/host.rs` safety fix
- [Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md) - future browser IPC redesign
