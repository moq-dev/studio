# [S] Fix browser reload race after renderer crash

## Goal

Reloading a browser source after its renderer crashes deterministically starts
the new page in a live renderer, both in production and in
`a_crash_after_drawing_leaves_the_canvas`, without failing with the previous
page's crash (`browser: the page's renderer stopped (64000): 64000`).

Non-goals: retries, sleeps, or looser assertions in the test or runtime;
Windows browser-source bring-up
([#450](https://github.com/moq-dev/studio/pull/450)); or browser helper
shutdown sealing
([Seal browser::Helper on engine shutdown and bound CEF helper teardown](/quest/m0/resilience/browser-helper-teardown-safety.md)).

## Plan

Decided 2026-12-26 (triage of `#459`): ✅ reproduce and fix the proven root
cause rather than adding a speculative test-only PID wait or closing as a
flake (rejected: blind test-only wait without proving whether production reload
can hit the same reuse race; closing as flake).

Verified code layout on `main` (note: the path in `#459` is stale — the test
lives in `rs/moq-scene/tests/browser.rs`, not `rs/moq-studio/tests/browser.rs`):

- Test kill loop and reload sequence:
  `rs/moq-scene/tests/browser.rs:734-763` (`a_crash_after_drawing_leaves_the_canvas`),
  `reload` at `rs/moq-scene/tests/browser.rs:134-139`, `until_center` at
  `rs/moq-scene/tests/browser.rs:187-206`, and `helper` / `renderers` /
  `is_renderer` at `rs/moq-scene/tests/browser.rs:1096-1140`.
- Studio-side routing already isolates old and new page IDs:
  `Sources::restart` (`rs/moq-scene/src/source.rs:463-467`) immediately removes
  and drops the old `Feed`, and `Instance::open`
  (`rs/moq-scene/src/browser/run.rs:256-282`) allocates a monotonic `Id` via
  `self.next.fetch_add(1, Ordering::Relaxed)` and registers its `Route` before
  queuing `Command::Open`.
- Therefore, `Status::Failed("browser: the page's renderer stopped (64000): 64000")`
  on the reloaded page cannot be a stale event from the old `Id`; it must come
  from CEF firing `HelperRequest::on_render_process_terminated`
  (`rs/moq-scene/src/browser/host.rs:1087-1097`) for the **new** browser
  created in `open()` (`rs/moq-scene/src/browser/host.rs:395-427`).

Hypothesis to test first:

1. **Test-side spare-renderer kill race**: the kill loop at
   `rs/moq-scene/tests/browser.rs:744-753` sends `kill -ABRT` to *every*
   renderer under `helper` (both the active page's renderer and any spare
   renderer CEF keeps warm), then waits only for the first page to fail
   (`until_failed("page")`) and the canvas to clear (`until_center(BLUE, &["page"])`),
   without confirming that every signaled renderer PID has exited and been
   observed by CEF. Under load, a dying spare renderer can still be handed to
   the freshly opened browser on `studio.reload("page")`, firing
   `on_render_process_terminated(64000)` on the new `Id`.
2. **Helper-side close/open ordering race**: check whether `Command::Close(old_id)`
   followed immediately by `Command::Open(new_id, open)` in
   `rs/moq-scene/src/browser/host.rs:385-437` can also reuse an exiting or
   crashed `RenderProcessHost` in production before `on_before_close` finishes
   tearing down `old_id`.

Implementation steps:

1. **Reproduce deterministically without loading the host CPU**:
   - Add temporary diagnostic logging for signaled renderer PIDs, `/proc/<pid>`
     reaping state, `Command::Open` / `Command::Close` IDs, and
     `on_render_process_terminated` `(id, status, error_code)`.
   - Pin the test binary to a single core with `taskset` (never run CPU load
     generators such as `stress` or `stress-ng` on shared hosts) and run
     `a_crash_after_drawing_leaves_the_canvas` repeatedly under `just render-sw`
     until the 64000 failure reproduces and proves which hypothesis triggers it.
2. **Fix the proven root cause (no retries or sleeps)**:
   - If caused by the test killing a spare renderer whose exit CEF has not yet
     reaped: either target only the page's active renderer, or wait
     deterministically for every signaled PID to exit before calling
     `studio.reload("page")`.
   - If caused by a real helper-side renderer-reuse race in
     `rs/moq-scene/src/browser/host.rs`: serialize or isolate the reload
     browser creation against the crashed browser's teardown so a production
     reload after `on_render_process_terminated` never attaches to a dying
     renderer, and keep a focused regression test covering crash-then-reload.
3. **Remove temporary diagnostics and validate**:
   - Run `just ci` and repeated runs of the `browser` suite via `just render-sw`
     (including under `taskset` single-core pinning).

## Hosts

- linux - reproduces and verifies the CEF crash-reload race under `just render-sw` with `taskset`

## Closes

- [#459](https://github.com/moq-dev/studio/issues/459)

## Related

- [feat(scene): browser sources on Windows](https://github.com/moq-dev/studio/pull/450) - draft PR that heavily edits `rs/moq-scene/src/browser/` and `rs/moq-scene/tests/browser.rs`; sequence this quest after `#450` lands
- [Seal browser::Helper on engine shutdown and bound CEF helper teardown](/quest/m0/resilience/browser-helper-teardown-safety.md) - sibling `browser/host.rs` and `browser/run.rs` safety work
- [Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md) - open PR `#488` also edits `rs/moq-scene/src/browser/`
