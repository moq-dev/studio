# [S] Add bounded local pipeline diagnostics and frame-budget telemetry

## Goal

`moq-studio` maintains a bounded in-memory pipeline event ring buffer
(`Diagnostics`) and rolling program-tick stage timings (state lock wait,
source sync, compositor render, GPU export, vcam offer), exposed in
`--control` `Snapshot` JSON state and a copyable diagnostics summary inside
Health Details so live studio glitches can be diagnosed in seconds without
adding any default window chrome.

Non-goals: subscribing to remote viewer `.echo` or relay `.stats` streams
(removed by
[Simplify Health to local stream health only](/quest/m0/prune/simplify-health.md)),
adding persistent FPS/telemetry overlays to the default window chrome (per
`AGENTS.md`), or adding new network telemetry endpoints.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ keep diagnostics
strictly local, bounded in memory, and surfaced only in `--control` JSON and
Health Details' existing window (rejected: adding a status-bar metrics widget
or external log shipper, which violates `AGENTS.md`'s simple-window rule).

Why this matters:

- Today live studio glitches (lock contention between UI and `run_program`,
  transient `compositor.render` failures, encoder opens/failures, vcam
  callback failures, audio clock jumps, and browser helper restarts) either
  leave only scattered log lines or disappear once overwritten by the next
  health tick.
- `--control` (`rs/moq-studio/src/control.rs`) already returns structured
  JSON state for agent-first debugging and automated checks, and Health
  Details (`rs/moq-studio/src/ui/live.rs`) already gives streamers a place to
  inspect deep local stream health on demand.

Implementation steps:

1. **Bounded `Diagnostics` ring buffer (`rs/moq-studio/src/diagnostics.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Add a fixed-capacity (`256`-entry) `VecDeque` ring buffer behind a
     short-held `Mutex` recording timestamped typed events (`RenderError`,
     `AudioClockJump`, `EncoderEvent`, `RelayStateChange`, `SourceFault`,
     `VcamFault`, `BrowserHelperEvent`, `FrameOverrun`).
   - Record rolling p50/p95/max timings (over a small fixed sample ring,
     zero per-frame heap allocation) inside `Engine::run_program`
     (`engine.rs:2024-2167`) for `state_lock_wait`, `sources_sync`,
     `compositor_render`, `gpu_export`, and `vcam_offer`.
   - Emit a rate-limited `tracing::warn!` when a program frame exceeds its
     frame period (`Duration::from_secs(1) / framerate`).
2. **Expose in `--control` and Health Details (`rs/moq-studio/src/control.rs`, `rs/moq-studio/src/ui/live.rs`)**:
   - Include `diagnostics` (recent events + rolling stage timings) in
     `Studio::describe()` for `--control` `Snapshot` responses.
   - Add a single **Copy diagnostics** action inside the existing Health
     Details window (formatting redacted relay endpoints, encoder info,
     stage timings, and recent ring-buffer events — never tokens or secrets).
3. **Tests**:
   - Add unit tests verifying ring-buffer eviction stays bounded at capacity,
     redacts URLs/tokens in formatted diagnostic output, and appears in
     `--control` `Snapshot` JSON state.

Validation: `just ci` passes.

## Related

- [Simplify Health to local stream health only](/quest/m0/prune/simplify-health.md) - simplifies the Health Details window this adds Copy diagnostics to
- [Replace blocking Rung channel with coalescing mailbox and surface render failures](/quest/m0/resilience/nonblocking-rung-and-render-errors.md) - emits render-error events into the ring buffer
- [Bound audio bus advance per tick and skip cleanly across host sleep jumps](/quest/m0/resilience/bounded-audio-clock-advance.md) - emits audio clock-jump events into the ring buffer
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - uses `state_lock_wait` telemetry to validate lock removal
