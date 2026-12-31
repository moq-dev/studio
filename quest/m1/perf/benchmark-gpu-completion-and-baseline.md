# [S] Split GPU completion from CPU submit in mixer benchmark and record hardware baseline

## Goal

Update `rs/moq-studio/src/benchmark.rs` to measure CPU command recording and
submission (`cpu_submit_ns`) separately from GPU queue completion
(`gpu_complete_ns`), explicitly tagging every run with adapter name, backend,
`wgpu::DeviceType`, exporter `Route` (`Gpu` or `Readback`), and completion
measurement method (`sync-wait`, plus optional `timestamp-query` where
supported without editing `moq/`). Discard warm-up ticks before sampling, fix
tail percentile indexing to nearest-rank, report `p50`/`p95`/`max` (keeping
Lavapipe sample counts bounded), keep `rs/moq-studio/README.md` and
`CONTRIBUTING.md` in lockstep, and record the first hardware GPU baseline
(RTX 3070 Ti or RX 9070 host) in `quest/m1/perf/README.md` before
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)
runs.

Non-goals: editing `moq/` (prohibited by `AGENTS.md`), adding a synthetic
GPU-delay regression fixture in `just ci` (`Gpu::noop()`) or `just render-sw`
(synchronous CPU Lavapipe), gating CI on wall-clock timing thresholds, or
implementing the single-submit export refactor itself.

## Hosts

- linux - records the hardware GPU baseline on the RTX 3070 Ti or RX 9070 host

## Plan

Settled 2026-12-31 (orchestrator triage of `#641`, independent of
[pin-batched-export](/quest/m1/perf/pin-batched-export.md) and ordered ahead of
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)):

- **Separate `[S]` quest ahead of `single-submit-export-pipeline`:** ✅ land
  benchmark validity fixes, docs updates, and the hardware GPU baseline now so
  `single-submit-export-pipeline` has an apples-to-apples before/after baseline
  without blocking on upstream `moq-dev/moq#13820` (rejected: folding into
  `single-submit-export-pipeline.md`, which invalidates clean before/after
  comparison and blocks on `#13820`; fixing immediately without a quest since
  the metric/sample contract, docs updates, and hardware GPU baseline
  collection via `host-load pick` belong in a scoped quest).
- **Split `cpu_submit_ns` from `gpu_complete_ns` via explicit sync-wait:** ✅
  measure `gpu_complete_ns` with `device.poll(wgpu::PollType::wait_indefinitely())`
  immediately after the tick's GPU submissions and **before**
  `EncoderProbe::encode` and `readback_pending.wait()`, tagging the method as
  `sync-wait` (with optional `timestamp-query` only where the adapter supports
  `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS` without touching `moq/`),
  so CPU H.264 encoding and RGBA readback memcpy never contaminate GPU
  completion time (rejected: using `wgpu` timestamp queries as the sole metric,
  since Metal/Lavapipe do not universally support them and `moq-video`'s
  pre-batched `Exporter::copy` submits internally inside `moq/`).
- **Unit-test summary/percentile/warm-up math in CI and verify hardware
  separation on a GPU host:** ✅ test percentile indexing, warm-up discard, and
  metric aggregation in `just ci` without requiring a synthetic GPU-delay
  regression fixture (`just ci` runs `Gpu::noop()` and `just render-sw` runs
  synchronous CPU Lavapipe), and verify CPU-vs-GPU separation directly on the
  RTX 3070 Ti or RX 9070 baseline run.

Verified current gaps on `main` (`8f3e322c`, PR `#638`):

- `rs/moq-studio/src/benchmark.rs:26`: `MEASURED_TICKS = 30`.
- `rs/moq-studio/src/benchmark.rs:78-87`: `EncoderProbe::encode` combines
  `pending.wait()` with synchronous CPU `self.encoder.encode(&frame)`.
- `rs/moq-studio/src/benchmark.rs:114-219`: `setup` performs zero warm-up
  compositor/export ticks after opening the compositor, scalers, readback, and
  exporters.
- `rs/moq-studio/src/benchmark.rs:222-313`: `Harness::tick` computes `elapsed`
  at lines 288-291 before awaiting `full_pending`, `half_pending`, and
  `readback_pending` at lines 292-302, so asynchronous hardware GPUs only time
  CPU command recording and submission.
- `rs/moq-studio/src/benchmark.rs:315-319`: `percentile` uses floor division
  `(values.len().saturating_sub(1) * percentile / 100)`, so at 30 samples `p99`
  returns index 28 (second-slowest tick) instead of the tail maximum.
- `rs/moq-studio/src/benchmark.rs:327-371`: `mixer` emits a single
  `frame_time_ns` (`p50`/`p95`/`p99`) with no adapter, backend, `DeviceType`,
  exporter `Route`, or completion-method metadata.
- `rs/moq-studio/src/engine.rs:56-105`: `Gpu::new` logs `adapter.get_info()`
  and drops it instead of retaining `wgpu::AdapterInfo` on `engine::Gpu`.
- `moq/rs/moq-video/src/render/export.rs:265-272` already exposes
  `Exporter::route() -> Route` (`Gpu`/`Readback`), and
  `moq/rs/moq-video/src/render/device.rs:12-29` (`request_device`) passes
  caller `DeviceDescriptor` features through when supported.

Implementation steps:

1. **Expose `wgpu::AdapterInfo` on `engine::Gpu` (`rs/moq-studio/src/engine.rs:56-105`)**:
   - Store `wgpu::AdapterInfo` on `engine::Gpu` in `Gpu::new()` (and provide a
     noop `AdapterInfo` in `#[cfg(test)] Gpu::noop()`).
   - Print adapter name, backend, `DeviceType`, and the full/half exporter
     `Route` (`Gpu`/`Readback`) in benchmark output so hardware GPU runs and
     software Lavapipe runs are tagged unambiguously and never compared as one
     metric.
2. **Split `cpu_submit_ns` and `gpu_complete_ns` (`rs/moq-studio/src/benchmark.rs:78-87, 222-313, 327-371`)**:
   - Record `cpu_submit_ns` from tick start (`compositor.render`, program
     snapshot, half-size scale + full/half `Exporter::copy`, off-air snapshot,
     and `readback.copy`) through the tick's last `queue.submit()`.
   - Immediately after the tick's GPU submits — and **before**
     `EncoderProbe::encode` (`pending.wait()` + CPU H.264 encode) and
     `readback_pending.wait()` (RGBA readback copy) — call
     `self._gpu.device.poll(wgpu::PollType::wait_indefinitely())` and record the
     total time from tick start to queue idle as `gpu_complete_ns` (or clearly
     documented submit-to-idle GPU wait plus end-to-end GPU completion; define
     and document the exact semantics unambiguously in both code and docs).
   - Tag the completion measurement method explicitly (`method=sync-wait`). If
     desired, optionally report an auxiliary `timestamp-query` reading only
     when the adapter supports `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`
     without touching `moq/`, noting that pre-batched `Exporter::copy` submits
     internally inside `moq/`.
   - Keep `gpu_copies`, `scene_submits`, `studio_submits`, `exporter_submits`,
     `readback_submits`, `total_submits`, and `encoder_load` as independent
     signals. Update `swole::Counter` registrations cleanly (`cpu_submit_ns`,
     `gpu_complete_ns`, etc.) without compatibility shims.
3. **Discard warm-up ticks, fix percentile math, and bound Lavapipe sampling (`rs/moq-studio/src/benchmark.rs:26, 114-219, 315-371`)**:
   - Execute and discard warm-up ticks (e.g. 5 ticks) before measuring so
     first-tick pipeline, scaler, and ring initialization do not pollute
     measured ticks.
   - Replace floor-division indexing in `percentile` (`benchmark.rs:315-319`)
     with nearest-rank indexing (`ceil(p * len / 100) - 1`, clamped to
     `0..len`) and always report `p50`, `p95`, and `max` (only emitting `p99`
     when the sample count justifies it, e.g. `>= 100`).
   - Do **not** unconditionally inflate `MEASURED_TICKS` on
     `wgpu::DeviceType::Cpu` (Lavapipe), where 12 sources take ~1 s/tick: keep
     Lavapipe bounded (e.g. 30 measured ticks on `DeviceType::Cpu`, higher or
     configurable sample count on hardware GPUs).
4. **Add unit tests that run in `just ci` and update docs in lockstep (`rs/moq-studio/src/benchmark.rs`, `rs/moq-studio/src/main.rs`, `rs/moq-studio/src/lib.rs`, `rs/moq-studio/README.md:33-50`, `CONTRIBUTING.md:57-65`)**:
   - Note that `rs/moq-studio/src/lib.rs:3` is gated by
     `#![cfg(feature = "mixer-bench")]` and `just test-rust` (`justfile:99`)
     runs nextest without `moq-studio/mixer-bench` (it only runs `cargo check`
     on benches with `mixer-bench`), so `#[cfg(test)]` tests placed solely
     inside `benchmark.rs` would never execute in `just ci`.
   - Extract the pure nearest-rank `percentile` (covering 1-element,
     30-element, and 100-element slices), warm-up exclusion, and metric summary
     aggregation math into a small default-compiled module included by `main.rs`
     (so `just test-rust` / `just ci` compiles and runs its unit tests with no
     duplicate lib build) as well as `lib.rs` / `benchmark.rs` — or wire an
     explicit `justfile` test step running `benchmark::` lib tests with
     `--features moq-studio/mixer-bench`.
   - Update `rs/moq-studio/README.md` (`:33-50`) and `CONTRIBUTING.md`
     (`:57-65`) in the same PR to match the split `cpu_submit_ns` /
     `gpu_complete_ns` metrics, `p50`/`p95`/`max` tail reporting, adapter/route/
     method tags, hardware codec feature flags (`nvidia` default on NVIDIA,
     `moq-studio/vulkan-video` on AMD for `Route::Gpu` — note `vaapi` and
     `openh264` take `Route::Readback`), and hardware-vs-Lavapipe separation.
5. **Collect and record the first `Route::Gpu` hardware GPU baseline (`quest/m1/perf/README.md`)**:
   - Select a hardware GPU host (`host-load pick`, RTX 3070 Ti or RX 9070),
     enable its GPU-export hardware encoder feature so every exporter takes
     `Route::Gpu` (default `nvidia` on the RTX 3070 Ti;
     `--features moq-studio/mixer-bench,moq-studio/vulkan-video` on the RX 9070
     — do **not** run with `openh264` or `vaapi`, which both take
     `Route::Readback` on Linux per
     `moq/rs/moq-video/src/encode/backend/mod.rs:275-284, 387-420` and cannot
     serve as a GPU-export baseline), and run the benchmark across 1, 4, and 12
     sources in release mode (`swole bench` / `cargo bench`, repeated trials
     per `quest context perf`).
   - Verify `Exporter::route()` reports `Route::Gpu` and `gpu_complete_ns`
     separates cleanly from `cpu_submit_ns` on asynchronous hardware execution,
     and record the baseline table (host/adapter, backend, `DeviceType`, codec
     features, exporter `Route`, method, sample count, `cpu_submit_ns` and
     `gpu_complete_ns` `p50`/`p95`/`max`, `gpu_copies`, per-stage and total
     submits, `encoder_load`) in `quest/m1/perf/README.md`.

Validation: `just ci` and `just render-sw` pass (including new benchmark math
unit tests and doc contract tests), Lavapipe benchmark runs stay bounded and
emit tagged metrics, and a recorded hardware GPU baseline lands in
`quest/m1/perf/README.md`.

## Related

- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - uses this benchmark and hardware baseline for before/after verification

## Closes

- [#641](https://github.com/moq-dev/studio/issues/641)
