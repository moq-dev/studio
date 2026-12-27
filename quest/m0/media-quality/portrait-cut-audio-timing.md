# [S] Fix portrait-cut audio timing under concurrent software rendering

## Goal

Identify why concurrent software rendering can delay the portrait-cut tone's
first audible sample past `run.begun + AUDIO_PERIOD` in
`engine::tests::the_program_and_a_portrait_cut_together`, fix the underlying
source, bus, or encoder timing gap without weakening the 10 ms synchronization
guarantee or serializing `just render-sw`, and cover the failure mechanism with
a deterministic `kio::clock` regression test.

Non-goals: loosening `AUDIO_PERIOD`, adding sleeps or retries, forcing
`NEXTEST_TEST_THREADS=1`, or duplicating the 500 ppm host clock slew and
suspend-drift work in
[Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md).

## Plan

Verified failure and code paths on `main`:

- During parallel `just render-sw` on Linux Lavapipe,
  `engine::tests::the_program_and_a_portrait_cut_together`
  (`rs/moq-studio/src/engine.rs:4411-4581`) intermittently heard the tone
  241 ms after `run.begun` (`played 11.086452449s, heard 11.3277945s`,
  exceeding `AUDIO_PERIOD = 10ms`), while passing on the same head with
  `NEXTEST_TEST_THREADS=1`.
- Three contention drop paths exist between `play_clip` and the encoded audio
  track:
  1. `play_clip` (`rs/moq-scene/src/source.rs:1677-1790, 1869-1882`) records
     `run.begun = now + WRITE_LEAD` (`50ms`, `source.rs:1729-1738`) before
     `handing` writes samples to the bus; a >50 ms CPU stall between recording
     `begin` and writing causes `Writer::write_exact`
     (`rs/moq-scene/src/playout.rs:44, 303-331`, line `315`:
     `from = position.max(self.end).max(*next as i128)`) to silently trim or
     drop leading frames.
  2. `mix::encode` (`rs/moq-studio/src/mix.rs:184-206`) falls >200 ms behind
     `run_audio`, so `moq_audio::bus::Reader`
     (`moq/rs/moq-audio/src/bus.rs:84`, `RETENTION = 200ms`) evicts blocks and
     `mix::encode` calls `audio.reanchor()` across the gap.
  3. `advance_audio` (`rs/moq-studio/src/engine.rs:971-1002, 1840-1853`,
     `MAX_CATCHUP = 200ms` from `#540`) calls `mixer.skip(frames)` on >200 ms
     stalls without mixing blocks.

Implementation steps:

1. **Instrument and isolate the exact contention path**:
   - Trace the recorded play timestamp (`run.begun`), first `handing` bus write
     (including any leading samples trimmed in `Writer::write_exact`),
     `advance_audio` skips, `mix::encode` `audio.reanchor()` events, output
     audio frame timestamps, and first sample crossing the viewer threshold on
     one monotonic clock.
   - Distinguish observer/viewer scheduling delay from actual late timestamps
     on the published audio track.
2. **Fix the proven root cause**:
   - Address whichever boundary actually drops or delays the tone's leading
     samples while preserving the `AUDIO_PERIOD` (10 ms) lip-sync guarantee
     and default parallel `just render-sw` concurrency.
   - If diagnosis points to `moq_audio::bus::RETENTION` or missing drop
     telemetry on `bus::Reader`, land the upstream change in `moq-dev/moq`
     first with a moq-side test and bump `moq/` via `just upgrade-moq`.
   - If diagnosis proves live-drop behavior is intentional under severe CPU
     starvation, surface that design tension as a maintainer decision rather
     than loosening `AUDIO_PERIOD` or serializing `render-sw`.
3. **Clean up stale test comment (`rs/moq-studio/src/engine.rs:4554-4558`)**:
   - Update the stale `Live`-bus comment above the `early = 2 * AUDIO_PERIOD`
     assertion so it accurately describes the `positioned` bus /
     `Writer::write_exact` timing behavior.
4. **Deterministic regression test**:
   - Add a deterministic `kio::clock` test that reproduces the isolated stall
     or contention boundary without loading the host CPU and asserts the tone's
     first audible sample lands within the synchronization bound.

Validation: `just ci` and default-concurrency `just render-sw` pass.

## Closes

- [#492](https://github.com/moq-dev/studio/issues/492)

## Related

- [Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md) - addresses 500 ppm clock slew and suspend drift rather than 241 ms contention drops
