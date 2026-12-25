# [S] Deduplicate shutdown and enforce Engine::release() in all tests

## Goal

[`rs/moq-studio/src/shots.rs`](/rs/moq-studio/src/shots.rs) shares
production's single [`shutdown`](/rs/moq-studio/src/main.rs) path, every
`shots.rs` test tears down through a sync RAII window guard that calls
`Engine::release()`, and every `engine.rs` test finishes with an explicit
async `close()` + `Engine::release()` check, closing the remaining test
teardown leaks without colliding with `m1/perf`'s actor rewrite.

Non-goals: redesigning production `Engine` ownership or refactoring
`Mutex<State>` into an actor + `ArcSwap` snapshot (owned by
[Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md)).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`, refined in `/quest-review`):

- ✅ Narrow to deduplicating `shots.rs::quit` onto `crate::shutdown`, adding a
  sync RAII drop guard for `shots.rs` window tests (fixing `shots.rs:3122`),
  and ending every `engine.rs` test with an explicit async `close()` +
  `release().expect(...)` helper (rejected: adding a production `EngineSession`
  and `EngineWeak` wrapper now, because production already shares `main.rs::shutdown`,
  `until_stopped` already cancels `grade()` and drops its `Arc<Engine>` on
  `stop()`, detached `hotkeys`/`controls`/`ui` handles already use `Weak`, and
  `m1/perf/engine-actor-and-output-ring.md` reworks `Engine` ownership).

Why this matters:

- Lifecycle/teardown leaks have caused 9 dedicated fix PRs (`#22`, `#23`,
  `#79`, `#95`, `#175`, `#219`, `#327`, `#329`) and 39 confirmed-fixed review
  findings across 26 PRs.
- Production already routes `quit`, `Window::leave`, and `control/headless.rs`
  through `main.rs::shutdown` (`rs/moq-studio/src/main.rs:264`), and
  `Engine::release` (`rs/moq-studio/src/engine.rs:1600`) detects leaked
  references at shutdown — but test teardown still has two gaps:
  1. `shots.rs::quit` (`shots.rs:4319`) duplicates `shutdown` instead of
     calling `crate::shutdown`, and `shots.rs:3122`
     (`a_narrow_window_picks_a_page_from_its_menu`) ignores `started` and
     never calls `quit` at all, risking `VkDevice` drop during `exit()`
     (`#79`, `#329`).
  2. All 24 `engine.rs` tests call `.stop()` (19 call `.close()`) and **0 call
     `Engine::release()`**, so a newly introduced strong `Arc<Engine>` leak in
     `engine.rs` goes undetected by unit and `render-sw` tests.

Implementation steps:

1. **Share `crate::shutdown` in `shots.rs` and add a sync RAII guard (`rs/moq-studio/src/shots.rs`, `rs/moq-studio/src/main.rs`)**:
   - Have `shots.rs::quit` call `crate::shutdown` (plus `engine.release().expect("the studio is released")`)
     so `shots.rs` never drifts from production's clip/recorder/autosave/relay
     drain order.
   - Wrap the `(Harness, Arc<Started>, runtime)` tuple returned by `shots.rs::window()`
     in a sync `TestWindow` RAII guard whose `Drop` drops the harness first
     and then invokes `quit` (safe because every `shots.rs` test is a sync
     `#[test]` owning its own `tokio::runtime::Runtime`, never running inside
     `#[tokio::test]`), fixing `shots.rs:3122` and preventing any future
     `shots.rs` test from forgetting teardown.
2. **Enforce `close()` + `release()` in every `engine.rs` test (`rs/moq-studio/src/engine.rs`)**:
   - Add an explicit async test helper `shutdown_engine(engine: Arc<Engine>)`
     that calls `engine.stop()`, `engine.close().await`, `engine.autosave.close()`,
     and `engine.release().await.expect("the engine is released")` (explicit
     async helper rather than blocking inside `Drop`, which would panic in
     `#[tokio::test]`).
   - Update all `engine::tests` cases to finish through `shutdown_engine` and
     add a unit test confirming a deliberately retained `Arc<Engine>` fails
     `release()` cleanly.

Validation: `just ci`, `just render-sw`, and `just shots` pass with every
`engine::tests` and `shots.rs` test asserting `Engine::release()`.

## Related

- [Fix vcam teardown drain, zombie vcam nodes, and mid-opening quit leaks](/quest/m0/resilience/ordered-shutdown-and-thread-joins.md) - complements test-suite teardown with production `vcam` drain and `App::Opening` / `Window::leave` fixes
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - owns production `Engine` ownership redesign
- [Standardize deterministic manual-tick Engine tests on kio::clock](/quest/m0/dev-quality/deterministic-test-clock.md) - shares test harness ergonomics for `Engine`
