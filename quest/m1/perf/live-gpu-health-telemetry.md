# [S] Report non-blocking GPU frame time and submit count in live health telemetry

## Goal

Replace the CPU-only `health.frame_time_us` measurement in `moq-studio` with
true non-blocking GPU-completion frame time (via
`wgpu::Queue::on_submitted_work_done`), add per-tick `submit_count` to
`HealthSnapshot` and `ApiHealth`, and display both in `js/studio`'s Health
panel — aligning production telemetry directly with `VISION.md` and `AGENTS.md`
("measure by frame time (including GPU completion), GPU copies, `queue.submit()`
count, and encoder load").

Non-goals: calling `device.poll(Wait)` on the `Program` actor thread (forbidden
in live production), changing the mixer benchmark's offline `sync-wait` mode, or
measuring end-to-end glass-to-glass network latency (owned by
[glass-to-glass-latency-harness](/quest/m1/perf/glass-to-glass-latency-harness.md)).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ break cleanly pre-1.0 by replacing CPU-only `frame_time_us` with
non-blocking GPU-completion `frame_time_us` and adding `submit_count: u64` to
`ApiHealth` (rejected: adding a second `gpu_frame_time_us` field alongside CPU
`frame_time_us`; leaving `frame_time_us` CPU-only).

Verified current gap on `main`:

- `rs/moq-studio/src/engine/program.rs:1696` sets
  `self.render.health.frame_time = Some(started.elapsed());` immediately after
  `compositor.render(...)`, before `video.send(...)` and before GPU completion.
- `rs/moq-studio/src/api.rs:1405-1417` (`ApiHealth`) exposes only
  `frame_time_us`, `gpu_copies`, `encoder_load`, and `render_error` — omitting
  `submit_count`.

Implementation steps:

1. **Non-blocking GPU-completion timing (`rs/moq-studio/src/engine/program.rs`,
   `rs/moq-studio/src/engine.rs`)**:
   - Record a lightweight tick start timestamp (`std::time::Instant::now()`, or
     monotone clock reading compatible with `kio` tests) at tick start, and
     after compositing + export submission register a non-blocking
     `gpu.queue.on_submitted_work_done(...)` callback (at most one in-flight
     sample at a time, e.g., guarded by an `AtomicBool`, so callbacks never
     pile up on slow GPUs or noop devices) that stores the completed GPU
     duration in an atomic `AtomicU64` (`frame_time_us`).
   - Drive periodic non-blocking `gpu.device.poll(wgpu::PollType::Poll)` on the
     render tick so `on_submitted_work_done` fires promptly without ever
     blocking the actor thread.
   - Ensure `wgpu::Device::noop` tests still populate deterministic non-blocking
     values without stalling or using host timers under `KIO_DENY_HOST_TIMERS`.
2. **Per-tick `submit_count` tracking (`rs/moq-studio/src/engine.rs`,
   `rs/moq-studio/src/engine/program.rs`, `rs/moq-studio/src/engine/export.rs`,
   `rs/moq-studio/src/api.rs`)**:
   - Attach `moq_scene::SubmissionCounter` to the production `Compositor` and
     `Scalers` and count studio snapshot, exporter, and readback submits per
     tick (lightweight relaxed atomics reset each rendered tick, reporting the
     latest rendered tick's `submit_count: u64` in `HealthSnapshot` and
     `ApiHealth`).
3. **Web UI, wire contract, and docs lockstep (`js/studio/`, `README.md`,
   `doc/api.md`, `doc/producer.md`, `doc/egress-and-recording.md`)**:
   - Add `submit_count: number` to `Health` in `js/studio/src/producer/state.ts`,
     `js/studio/src/producer/fake.ts`, and `js/studio/src/contract.ts`.
   - Render `submit_count` alongside GPU `frame_time_us`, `gpu_copies`, and
     `encoder_load` in `js/studio/src/producer/topbar.ts`'s Health popover.
   - Update `doc/api.md`, `doc/producer.md`, `doc/egress-and-recording.md`, and
     `README.md` to document `submit_count` and clarify that `frame_time_us`
     measures GPU completion.
4. **Verification**:
   - Add a `render-sw` test asserting non-zero `frame_time_us` (GPU completion)
     and `submit_count` on live rendered frames, plus `test-wire` Rust↔TS
     contract verification. Run `just ci`.

## Related

- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - drives `submit_count` down to 1
- [Clean up mixer benchmark crate pollution, binary fixture, and measurement bugs](/quest/m1/perf/cleanup-mixer-benchmark.md) - shares GPU submit accounting cleanly without dead production code
