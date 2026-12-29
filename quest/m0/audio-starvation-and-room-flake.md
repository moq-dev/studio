# [S] Decouple audio decoding and mixing from the render thread and remove test-only renewal clamp

## Goal

Eliminate Lavapipe-induced broadcast audio starvation in `Program` (both
broadcast source decoding and the 10 ms `Mixer::advance_to` / `encode_audio`
clock), remove the production-code `#[cfg(test)]` 1-second guest renewal clamp
added in `#595`, and close [#606](https://github.com/moq-dev/studio/issues/606)
with a deterministic guest-room audio test free of stale-peak synchronization
races.

Non-goals: rewriting `moq-scene`'s audio mixer or changing guest token minimum
expiry (`MIN_EXPIRY = 60s`).

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

- **Issue `#606` & audio thread isolation:** ✅ decouple both `source_tasks`
  decoding and the 10 ms audio mixing/encoding tick from `Program`'s synchronous
  Lavapipe render execution, and remove `guests.rs`'s `#[cfg(test)]` 1-second
  renewal clamp (rejected: closing `#606` solely on `#612`'s `room.rs` reader
  change while leaving audio decode and `Mixer::advance_to` sharing the
  Lavapipe render thread).

Implementation steps:

1. **Decouple source decoding and the audio mixer clock from synchronous GPU rendering (`rs/moq-studio/src/engine.rs`)**:
   - Currently `Engine::start` (`rs/moq-studio/src/engine.rs:366`) runs
     `Program::run` on a `current_thread` Tokio runtime that executes
     `compositor.render(...)` (Lavapipe), `audio_interval` (`mixer.advance_to`
     + `encode_audio`, `engine.rs:1501`), and all `Sources::sync_routed`
     drivers (`self.render.source_tasks`, `engine.rs:2052`) on the *same* OS
     thread. Any >200 ms Lavapipe frame blocks both broadcast Opus decoding and
     `Mixer::advance_to`, triggering `driver.skip(gap)` and audible dropouts.
   - Move `source_tasks` onto the caller's multi-threaded Tokio runtime handle
     captured in `Engine::start` (keeping clean task tracking and `abort_all()`
     on shutdown), AND isolate the 10 ms `mixer.advance_to` + `encode_audio`
     loop from synchronous `compositor.render(...)` (e.g., dedicated audio
     clock thread/task communicating encoder failures back via `ProgramEvent`,
     so a slow GPU frame can never stall `Mixer::advance_to` past `bus::REACH`).
2. **Remove the `#[cfg(test)]` renewal clamp (`rs/moq-studio/src/guests.rs`, `rs/moq-studio/src/api/test/room.rs`)**:
   - Delete `#[cfg(test)] let period = period.min(Duration::from_secs(1));`
     from `Renewal::connect` (`rs/moq-studio/src/guests.rs:989-994`).
   - Add a `#[cfg(test)]` renewal-period override strictly on `Joining` /
     `Renewal::connect` (never on CLI `guests::Config`) defaulting to
     `room.expiry / 2`, so `room.rs` opts into a short renewal interval
     explicitly, and add a dedicated `kio::clock::Manual` unit test proving
     production renewal fires at `room.expiry / 2`.
3. **Eliminate the stale-peak sync race in `api/test/room.rs` (`rs/moq-studio/src/api/test/room.rs`)**:
   - In `rs/moq-studio/src/api/test/room.rs:311-325`, do not rely on a potentially 100 ms-stale
     `PEAK_WINDOW` peak that can resolve immediately on the `PATCH /audio/bob`
     snapshot; ensure the test waits for a fresh post-edit mix / audio tick
     after all three strips are actively delivering, while preserving all
     existing 400/700/1100 Hz amplitude and 20 dB exclusion assertions.
   - Keep `#612`'s `Start::Oldest` / `delay.max = None` / `audio_pts` fixes and
     verify repeated parallel `just render-sw` runs pass without missing guest
     tones.

Validation: `just ci`, `just render-sw`, and repeated runs of `guests_join_renew_mix_and_leave` under parallel `gpu-render` concurrency pass cleanly; manual-clock unit test verifies `room.expiry / 2` renewal timing.

## Closes

- [#606](https://github.com/moq-dev/studio/issues/606)
