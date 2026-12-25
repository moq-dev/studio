# [S] Adopt soft-ramped live audio underflow and surface silent glitch telemetry

## Goal

Studio adopts upstream `moq-audio` soft-ramped `Correction::Fixed`
underflow/pad transitions (eliminating audible step-discontinuity clicks on
transient dropouts) and surfaces live audio bus underruns/overflows/trims,
`audio.reanchor()` discontinuities, and program clock skew in local health
and `--control` diagnostics so silent degradations never hide behind a green
health dot.

Non-goals: replacing `Engine::run_audio`'s existing dedicated `clocked("audio", ...)`
OS thread (`rs/moq-studio/src/engine.rs:1391,3584-3608`), changing monolithic
catch-up chunking or host-sleep `Driver::skip` (owned by
[Bound audio bus advance per tick and skip cleanly across host sleep jumps](/quest/m0/resilience/bounded-audio-clock-advance.md)),
building the base `Diagnostics` ring buffer or Copy diagnostics button (owned
by
[Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md)),
exposing `moq-video` capture `Stream::skipped()` (currently `pub(crate)` in
`moq-video`), or adding persistent default window chrome.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, narrowed in
`/quest-review`): ✅ pin upstream `moq-audio` soft-ramped `Correction::Fixed`
and read-only `bus::Live` counters
([moq-dev/moq#14159](https://github.com/moq-dev/moq/issues/14159)) and
surface live audio underruns/overflows/trims, `audio.reanchor()` counts, and
clock skew in local health and `--control` diagnostics (rejected: replacing
`clocked("audio", ...)`, which already runs `run_audio` on its own dedicated
OS thread and single-thread runtime; suppressing silent audio dropout metrics
from Health Details).

Why this matters:

- `moq_audio::bus::Bus::live` (`moq/rs/moq-audio/src/bus.rs:492-501`) uses
  `ring::Correction::Fixed { pad: true, trim: true }`. When a capture
  callback stalls or `run_audio` briefly lags past `LATENCY = 50 ms`,
  `ring.rs` emits hard zero-sample steps on underflow and re-priming pads
  (audible clicks, addressed upstream in
  [moq-dev/moq#14159](https://github.com/moq-dev/moq/issues/14159)).
- `rs/moq-studio/src/health.rs:58-77,220-250` only inspects encoder drops,
  hard source stalls, and relay transport metrics — it has zero visibility
  into live audio bus underruns/trims/overflows, `audio.reanchor()`
  discontinuities, or program clock skew, reporting `No problems.` throughout
  silent degradations.

Implementation steps:

1. **Bump `moq` pin** via `just upgrade-moq` once
   [moq-dev/moq#14159](https://github.com/moq-dev/moq/issues/14159) lands on
   `moq`'s `main` (bringing soft-ramped `Fixed` underflow/pad transitions and
   read-only `bus::Live` counters).
2. **Surface silent-glitch counters (`rs/moq-studio/src/engine.rs`, `mix.rs`, `health.rs`, `diagnostics.rs`)**:
   - Collect per-interval deltas for:
     - `bus::Live` underruns / dropped overflow frames / trims from upstream
       `moq-audio` counters;
     - `audio.reanchor()` discontinuity events in `mix::encode` /
       `encode_audio`;
     - program clock divergence (`|clock.capture(tick) - at|`) if any skew
       ever occurs.
   - Expose these in `health::Local` -> `health::Report` (emitting a
     `Verdict::Degraded` `Problem` when underruns, re-anchors, or clock skew
     occur in an interval) and record typed events into `Diagnostics` /
     `--control` JSON if
     [Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md)
     has landed.
3. **Tests**:
   - Add unit tests in `health::tests` verifying non-zero audio underrun,
     re-anchor, or clock-skew deltas produce a `Verdict::Degraded` `Problem`
     instead of `Ok`.

Validation: `just ci` passes.

## Waiting

- moq-dev/moq: soft-ramp `Correction::Fixed` underflow/pad transitions and
  expose `bus::Live` underrun/overflow/trim counters in `moq-audio`
  ([moq-dev/moq#14159](https://github.com/moq-dev/moq/issues/14159)) and pin
  the updated `moq` commit via `just upgrade-moq`. Check:
  `moq/rs/moq-audio/src/bus.rs` exposes read-only live-channel
  underrun/overflow/trim counters and `ring.rs` ramps `Fixed` underflow/pad
  transitions.

## Related

- [Bound audio bus advance per tick and skip cleanly across host sleep jumps](/quest/m0/resilience/bounded-audio-clock-advance.md) - handles `run_audio` catch-up chunking and host-sleep `Driver::skip`
- [Add bounded local pipeline diagnostics and frame-budget telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md) - provides the `Diagnostics` ring buffer and `--control` exposure
- [Simplify Health to local stream health only](/quest/m0/prune/simplify-health.md) - simplifies `rs/moq-studio/src/health.rs`
