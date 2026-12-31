# [M] Add 10-source GPU frame-time, copy, and submit benchmark harness

## Goal

Provide a repeatable, `swole`-compatible benchmark and GPU-submission
measurement harness in `rs/moq-studio/benches/` covering `VISION.md`'s North
Star workload — **10+ concurrent live video sources at 60–120 fps** with
simulcast downscaling and off-air preview — reporting frame time (p50/p95/p99),
full-frame GPU copies per tick, `queue.submit()` count per tick, and encoder
load on both hardware GPUs and software Vulkan (Lavapipe).

Non-goals: gating CI on wall-clock timing thresholds (explicit non-goal of
[m1/perf](/quest/m1/perf/README.md)), or implementing the single-submit
refactor itself (owned by
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)).

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the 24-hour PR
audit): establish mechanical frame-time, copy, and `queue.submit()`
measurements so GPU export regressions (such as extra per-frame submits) are
visible immediately and `single-submit-export-pipeline` has an objective
before/after baseline.

Implementation steps:

1. **Count per-tick `queue.submit()` calls without hiding upstream export submits (`rs/moq-scene`, `rs/moq-studio`)**:
   - Track exact `queue.submit()` counts in `moq-scene` (`Compositor`, `Effect`,
     `Scaler`) and `moq-studio` (`export::Tick::snapshot_frame`).
   - Because pre-batched `moq_video::render::export::Exporter::copy` submits
     internally inside `moq/` (`metal.rs:120`, `nv12.rs:219,270`,
     `vulkan.rs:307,940`, which `AGENTS.md` forbids editing here), also record
     each `Exporter::copy` and `Readback::copy` submission at the Studio call
     site and report both `studio_submits` and `exporter_submits` (plus their
     sum) per tick. Note in the harness that once `pin-batched-export` and
     `single-submit-export-pipeline` move export command-buffer submission to
     the caller, `exporter_submits` drops to 0 and the caller counter covers
     100% of GPU submissions directly.
2. **Add a multi-source GPU compositor + export benchmark reaching the real pipeline (`rs/moq-studio`)**:
   - Note that `moq-studio` is currently a binary crate without a `lib.rs` and
     `engine/export.rs` is `pub(super)`, so the `#[path]` pattern from
     `benches/sharing.rs` cannot import `Pool`, `Tick`, or `Scale`. Expose the
     minimal benchmark surface cleanly (either a small `rs/moq-studio/src/lib.rs`
     target consumed by `rs/moq-studio/benches/` or an ignored `bench::` target
     inside `moq-studio`, matching `swole bench` output conventions) so the
     harness exercises the production compositor, scaler, and export code rather
     than a copy.
   - Benchmark 1, 4, and 12 concurrent planar YUV video sources composited onto
     a 1080p canvas with active program + half-res simulcast downscale +
     optional off-air preview, reporting frame time (`p50`/`p95`/`p99`),
     full-frame GPU copies per tick, `queue.submit()` count per tick (Studio/
     Scene + upstream Exporter/Readback), and `encoder_load` (encoded frames/s
     matching `HealthSnapshot.encoder_load`).
   - Ensure `cargo check --locked --workspace --benches` compiles cleanly in
     default CI without requiring a GPU at compile time.
3. **Document baseline collection (`CONTRIBUTING.md`, `rs/moq-studio/benches/`)**:
   - Document the exact benchmark invocation (`cargo bench -p moq-studio` /
     `swole bench`) and how to compare frame-time percentiles, GPU copies,
     submit count, and encoder load before and after GPU pipeline changes.

Validation: `just ci` passes (including `--benches` compilation), and running
the new benchmark on Lavapipe (and hardware GPU if available) emits stable
frame-time (`p50`/`p95`/`p99`), GPU copy-count, total `queue.submit()` count
(including per-rung export submits), and `encoder_load` metrics across 1, 4,
and 12 sources.

## Related

- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - uses this harness to prove single-submit batching and copy elimination
