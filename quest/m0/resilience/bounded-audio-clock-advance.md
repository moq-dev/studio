# [S] Bound audio bus advance per tick and skip cleanly across host sleep jumps

## Goal

`Engine::run_audio` never passes an unbounded sample delta to
`moq_audio::bus::Driver::advance`, preventing multi-gigabyte allocations and
OOM crashes after laptop sleep/suspend or long scheduler stalls while keeping
audio bus timestamps aligned with the program clock via `bus::Driver::skip`
and `audio.reanchor()`.

Non-goals: rewriting `moq-audio`'s mixer internals inside `studio` (the
`Driver::skip` primitive belongs upstream in `moq-dev/moq` per `AGENTS.md`).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ wait on upstream
`moq_audio::bus::Driver::skip(frames: u64)`
([moq-dev/moq#14076](https://github.com/moq-dev/moq/issues/14076)) so Studio
both chunks normal catch-up advances into fixed `AUDIO_PERIOD`-sized steps
and leaps multi-second sleep jumps in O(1) without drifting `bus::Driver`
positions behind the video clock (rejected: silently dropping `written = due`
without advancing `bus.position()`, which permanently desynchronizes audio
from video; looping `advance(480)` for hours of sleep, which freezes audio
and floods silent packets).

Why this matters:

- `Engine::run_audio` (`rs/moq-studio/src/engine.rs:2214-2220`) computes
  `let frames = (due - written) as usize;` and passes it straight to
  `mixer.advance(frames)` (`watch::advance` at `rs/moq-studio/src/watch.rs:153-163`
  does the same until deleted by `drop-compose-and-published`).
- Inside `moq-audio` (`moq/rs/moq-audio/src/bus.rs:611-658`), `advance(frames)`
  resizes every mix and mix-minus `Vec<f32>` to `frames * channels` in one
  contiguous allocation whose capacity `buffer.clear()` never shrinks. A
  1-hour host suspend allocates over 1 GB per mix under `mixer.lock()` and
  crashes Studio.
- `rs/moq-studio/src/mix.rs:195-197` already detects `next != block.position`
  and calls `audio.reanchor()`, so jumping `bus::Driver` via `skip(frames)`
  integrates cleanly with live and recorded audio encoding.

Implementation steps:

1. **Chunk bounded catch-up and skip sleep jumps (`rs/moq-studio/src/engine.rs`)**:
   - Define `MAX_ADVANCE_STEP` matching `AUDIO_PERIOD` (480 frames at 48 kHz)
     and a discontinuity jump threshold (e.g. `MAX_CATCHUP = 500 ms` of
     frames).
   - Use `due.saturating_sub(written)`:
     - When `frames <= MAX_CATCHUP`, advance in `MAX_ADVANCE_STEP` chunks so
       transient jitter never drops audio and never grows `bus` output
       buffers past a single period.
     - When `frames > MAX_CATCHUP`, call `mixer.skip(frames)` to jump the
       bus timeline in O(1), advance `written = due`, and emit a structured
       `tracing::warn!` (and diagnostic event if
       [Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md)
       has landed) reporting the skipped duration.
   - Apply the same guard in `watch::advance` if `rs/moq-studio/src/watch.rs`
     still exists.
2. **Tests**:
   - Add a paused-clock (`kio::clock`) unit test advancing time by 1 hour on
     `Engine::run_audio` (or the extracted tick helper) and asserting it
     completes in O(1) without large allocations, advances `mixer.position()`
     to match the elapsed clock, and causes `mix::encode` to reanchor cleanly
     on the next block.

Validation: `just ci` passes.

## Waiting

- moq-dev/moq: add `moq_audio::bus::Driver::skip(frames: u64)`
  ([moq-dev/moq#14076](https://github.com/moq-dev/moq/issues/14076)) and pin
  the updated `moq` commit via `just upgrade-moq`. Check:
  `moq/rs/moq-audio/src/bus.rs` exposes `pub fn skip(&mut self, frames: u64)`
  on `Driver` advancing `position` in O(1) without allocating `frames * channels`.

## Related

- [Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md) - surfaces audio clock jumps in local diagnostics
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes `watch::advance`
