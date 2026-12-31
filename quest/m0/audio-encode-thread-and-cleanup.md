# [S] Move audio encoding off Tokio I/O and clean up audit defects

## Goal

Fix the verified runtime and boundary defects introduced during the 2026-12-30
hardening wave (`#614`, `#627`, `#628`, `#629`) without adding shims or
cosmetic file churn:

1. Keep synchronous Opus and AAC encoding out of Tokio's async I/O worker pool
   while preserving `kio::clock::Manual` test determinism and eliminating
   per-block PCM byte allocations.
2. Unify off-air and stale-opener `VideoOutput` teardown on
   `handles.video_stops` and delete `VideoOutput::stop_background()`.
3. Share one dangling-symlink-safe `canonicalize_missing` helper across
   `moq-scene` and `moq-studio`, delete the pre-1.0 `check_private` wrapper,
   and report the actual CLI flag name on path-resolution errors.
4. Fix the stale JPEG-only off-air comment in `js/studio/src/producer/preview.ts`.

Non-goals: re-splitting `rs/moq-studio/src/engine/program.rs` or
`rs/moq-studio/src/api.rs` into more files, or changing any public HTTP,
WebSocket, CLI, or `show.toml` contract.

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the 24-hour PR
audit): fix these four verified concrete defects in one focused `m0` quest
while skipping standalone monolith-splitting refactors.

Implementation steps:

1. **Move synchronous audio encoding off Tokio I/O (`rs/moq-studio/src/engine/audio.rs`, `rs/moq-studio/src/engine/program.rs`)**:
   - Currently `audio::Worker` (`rs/moq-studio/src/engine/audio.rs:106-256`)
     runs `output.encode()` directly inside `io.spawn(async move { ... })`,
     calling synchronous `moq_audio::encode::Producer::write` (resampling +
     Opus/AAC encoding) for up to 3 encoders while holding `std::sync::Mutex`
     and allocating a fresh `Vec<u8>` per 10 ms block.
   - Keep the `kio::clock::interval_at` tick + `mixer.advance_to(tick)` driver
     so `kio::clock::Manual` tests remain deterministic, and hand mixed blocks
     (and track install/clear/take control messages) to a dedicated
     `"program-audio-encode"` OS thread (or equivalent dedicated non-Tokio
     worker joined cleanly on shutdown) that owns the `Producer` instances
     directly without locking a mutex across Tokio tasks and reuses a scratch
     byte buffer for PCM serialization.
   - Preserve `ProgramEvent::AudioFailed`, per-track availability and error
     state (including AAC write error reporting, liveness status, and reopen/
     retry via `rs/moq-studio/src/engine/outputs.rs:144, 162, 319, 430`),
     `pts` watch publication, and clean audio tail flushing on shutdown.
2. **Unify off-air and stale-opener video teardown (`rs/moq-studio/src/engine/program.rs`, `rs/moq-studio/src/engine/render.rs`)**:
   - Route all four `stop_background()` callers — `stop_off_air_video`
     (`program.rs:1224`) and the late/stale `OffAirVideoReady` / `VideoReady`
     handlers (`program.rs:891, 897, 901`) — through
     `self.handles.video_stops.spawn_blocking(move || video.stop())` matching
     `stop_video` (`program.rs:1206-1211`), so shutdown drains retired video
     workers deterministically without blocking the program actor or leaking
     detached OS threads.
   - Delete `VideoOutput::stop_background` (`render.rs:208-219`).
3. **Deduplicate `canonicalize_missing` and drop `check_private` shim (`rs/moq-scene/src/source.rs`, `rs/moq-studio/src/destinations/store.rs`, `rs/moq-studio/src/destinations.rs`, `rs/moq-studio/src/destinations/test.rs`)**:
   - Expose or share the 40-hop dangling-symlink-safe `canonicalize_missing`
     implementation instead of maintaining the weaker inline closure in
     `destinations/store.rs:245-262` that lacks dangling-symlink resolution.
   - Delete the pre-1.0 compatibility wrapper `check_private`
     (`destinations/store.rs:221-223`), renaming `check_private_labeled` to
     `check_private(path, web, flag)` and updating its callers and tests.
   - Replace `.context("resolving the destinations file")`
     (`destinations/store.rs:219`) with `with_context(|| format!("resolving {flag}"))`
     so `--room-key`, `--tls-key`, and `--recordings` report accurate errors.
   - Add a regression test verifying a dangling symlink in a **parent
     directory** component (e.g. `link/secrets.toml` where `link` points to a
     missing directory inside `--web-dir`) is rejected by `check_private` (the
     final-component case is already caught by `autosave::resolve`, so the test
     must exercise a dangling parent directory).
4. **Fix stale preview doc comment (`js/studio/src/producer/preview.ts`)**:
   - Update the module doc comment (`preview.ts:1-6`) to reflect that off-air
     preview uses `/api/v1/moq`'s `off-air` broadcast rather than falling back
     to JPEGs.

Validation: `just ci` and `just render-sw` pass cleanly, including regression
tests covering off-air/stale-opener video teardown on shutdown, AAC mid-stream
failure reporting and retry, and dangling-parent-directory symlink rejection in
`check_private`.

## Related

- [headless-show-e2e](/quest/m0/headless-show-e2e.md) - exercises program + guest audio mixing and live outputs end-to-end
