# [M] Standardize deterministic manual-tick Engine tests on kio::clock

## Goal

`Engine` and `Compositor` tests advance transitions, fades, and health ticks
deterministically through `kio::clock`'s manual clock and a manual-tick test
mode instead of racing wall-clock background sleeps, and any remaining
paused-clock `moq-scene` tests using bare `yield_now()` loops around OS worker
threads are moved onto the existing `source::until` / `until_published`
helpers, eliminating load-sensitive timing flakes.

Non-goals: sharing the source Tokio runtime across sources (owned by
[Share source Tokio runtime and stream media files](/quest/m0/perf/shared-source-runtime-and-streaming-media.md)),
shrinking `shots.rs` `settle()` frame counts (owned by
[Speed up Software render](/quest/m0/ci-speed/software-render-fast.md)), or
removing `rs/moq-scene/src/source.rs:3167`'s zero-duration timer that keeps a
paused clock from advancing while `moq-video` OS threads decode.

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`, refined in `/quest-review`):

- ✅ Reuse `kio::clock`'s existing manual clock (`kio` `manual` feature, already
  in `rs/moq-studio/Cargo.toml` `[dev-dependencies]`) plus a manual-tick
  `Engine`/`Compositor` test mode, and keep `moq-scene`'s existing
  `source::until` / `until_published` / `until_time` paused-clock helpers
  (`rs/moq-scene/src/source.rs:3145-3190`) intact while migrating any remaining
  bare `yield_now()` OS-thread waits onto them (rejected: adding a bespoke
  `Clock` trait on `Compositor` only; re-creating `source::until` or removing
  its zero-sleep clock hold).

Why this matters:

- 24 confirmed-fixed review findings across 20 PRs plus 9 flake-fix PRs
  (`#51`, `#56`, `#100`, `#113`, `#190`, `#192`, `#225`, `#271`, `#370`) and 4
  nightly investigation PRs (`#283`–`#287`) stemmed from timing races in tests:
  1. Live wall-clock `program` ticks and transitions (e.g., 300 ms fades) race
     under Lavapipe/CI host load (`#271`, `shots::a_scene_removes_from_its_pad`).
  2. While `rs/moq-scene/src/source.rs:3145-3190` already provides
     `pub(crate)` `until` / `until_published` / `until_time` to hold a paused
     Tokio clock still while `moq-video` OS threads work, several test files
     still have bare `tokio::task::yield_now().await` spin loops
     (`source.rs:2905,3100,3708,4414`, `publish.rs:1554,1740,2105,2527`) that
     should be audited against that helper.

Implementation steps:

1. **Manual-tick test mode on `Engine` (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/shots.rs`)**:
   - Add a `#[cfg(test)]` manual-clock / manual-tick mode on `Engine` built on
     `kio::clock`'s manual clock so transition, fade, health-grading, and
     off-air/pad tests step the program clock explicitly (`engine.step(dt)`)
     instead of spawning a real-time wall-clock `program` sleep loop.
   - Migrate timing-sensitive `engine::tests` and `shots.rs` transition tests
     (including `a_scene_removes_from_its_pad`'s `#271` workaround) onto
     deterministic stepping so no test races a 300 ms real-time fade or 1 s
     `health::INTERVAL` under CPU load.
2. **Audit remaining `yield_now()` loops in paused-clock tests (`rs/moq-scene/src/source.rs`, `rs/moq-scene/src/publish.rs`)**:
   - Keep `source::until` (`source.rs:3160`), `until_published`, and
     `until_time` (including line 3167's zero-duration timer that holds the
     paused clock while OS decode/encode threads run).
   - Audit the remaining `tokio::task::yield_now().await` loops in `source.rs`
     and `publish.rs` tests and migrate any that wait on OS-thread work under
     `start_paused = true` onto `source::until` / `until_published`.
3. **Verify determinism**:
   - Run the migrated tests repeatedly (`cargo nextest run --stress-count 10`)
     to verify zero hangs or timing races.

Validation: `just ci` and `just render-sw` pass cleanly, and the migrated tests
pass 10 consecutive stress iterations.

## Hosts

- linux - exercises both `just ci` and Lavapipe `just render-sw` / `shots` transition tests

## Related

- [Deduplicate shutdown and enforce Engine::release() in all tests](/quest/m0/dev-quality/raii-engine-teardown.md) - pairs with test harness ergonomics for `Engine`
- [Speed up Software render: faster shots settle, parallel Render/Shots, and OIDC mbx](/quest/m0/ci-speed/software-render-fast.md) - covers Lavapipe `settle()` frame count
- [Share source Tokio runtime and stream media files](/quest/m0/perf/shared-source-runtime-and-streaming-media.md) - touches source runtime scheduling
