# [S] Fix media-clip audio timing under concurrent software rendering

## Goal

Identify why concurrent software rendering can delay a media clip's first
audible sample past `run.begun + AUDIO_PERIOD` (`#492`), fix the underlying
`moq-scene` source/bus/encoder timing gap without weakening the 10 ms
synchronization guarantee or serializing `just render-sw`, and cover the
failure mechanism with a deterministic `kio::clock` regression test.

Non-goals: loosening `AUDIO_PERIOD`, adding sleeps or retries, forcing
`NEXTEST_TEST_THREADS=1`, or keeping the retired dual-format portrait cut
scenario.

## Plan

Verified contention paths between `play_clip` and the encoded program audio
track:

1. `play_clip` (`rs/moq-scene/src/source.rs`) records
   `run.begun = now + WRITE_LEAD` (`50ms`) before `handing` writes samples to
   the bus; a >50 ms CPU stall between recording `begin` and writing causes
   `Writer::write_exact` (`rs/moq-scene/src/playout.rs`) to trim or drop
   leading frames.
2. `mix::encode` falls >200 ms behind audio bus advancement, so
   `moq_audio::bus::Reader` (`RETENTION = 200ms`) evicts blocks and
   `mix::encode` reanchors across the gap.
3. Audio catchup skips frames when stalls exceed 200 ms without mixing blocks.

Implementation steps:

1. **Instrument and isolate the exact contention path**:
   - Trace `run.begun`, first `handing` bus write (including any samples
     trimmed in `Writer::write_exact`), bus skip/reanchor events, output
     audio timestamps, and first audible sample on one monotonic clock.
2. **Fix the proven root cause**:
   - Fix whichever boundary drops or delays leading media-clip samples while
     preserving the 10 ms lip-sync bound under default parallel `just render-sw`.
   - If diagnosis points to `moq_audio::bus::RETENTION` or missing drop
     telemetry on `bus::Reader`, land the upstream change in `moq-dev/moq`
     first with a moq-side test and bump `moq/` via `just upgrade-moq`.
3. **Deterministic regression test**:
   - Add a deterministic `kio::clock` test in `moq-scene` / headless
     `moq-studio` that reproduces the isolated stall boundary without loading
     host CPU and asserts the clip's first audible sample lands within the
     synchronization bound.

Validation: `just ci` and default-concurrency `just render-sw` pass.

## Closes

- [#492](https://github.com/moq-dev/studio/issues/492)

## Related

- [Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md) - builds the headless audio/video program pipeline on `moq_mux::Clock`
