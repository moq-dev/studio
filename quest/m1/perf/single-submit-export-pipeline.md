# [M] Single-submit fused compositor, downscale, and simulcast export pipeline

## Goal

Every `program` tick in headless `moq-studio` collects command buffers from
scene compositing (`moq-scene::Compositor`), simulcast downscaling
(`moq-scene::Scaler`), and all active encoder exports
(`moq-video::render::Exporter`) into **one work-carrying `queue.submit()`**
(plus at most one trailing signal-only submit per tick on Linux Vulkan for
GPU-side timeline semaphore signaling per `moq`'s batched export design),
collapsing the baseline's **7 submits/tick and 5 `gpu_copies`/tick** down to
1 work-carrying submit and zero redundant full-frame intermediate snapshot
copies, and eliminating host-blocking `device.poll(Wait)` synchronization before
Vulkan encoding. `moq-scene` stays strictly UI-free.

Non-goals: single-pass Metal or Vulkan NV12 conversion and `unsafe`
`LoadOp::DontCare` (dropped upstream in
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) /
[moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)), or
rendering directly into encoder-owned export slots.

## Plan

Updated 2026-12-25 (per [moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424))
and refreshed 2027-01-01 (backlog vision audit — `Scaler::encode_into` and
cached `Scaler` `BindGroup` keyed by texture identity already landed in
`rs/moq-scene/src/scale.rs:398-430`):

`moq-video`'s batched `Exporter` returns command buffers (rather than
`Exporter::encode_into(&mut CommandEncoder)`) because Vulkan reused-slot
acquire barriers (`VK_QUEUE_FAMILY_EXTERNAL -> self.family`) must live in a
preceding command buffer before `wgpu` inserts its own layout barriers.

- **Composable compositor recording (`rs/moq-scene/src/compositor.rs`,
  `rs/moq-scene/src/effect.rs`)**:
  - Expose `Compositor::encode_into(&mut encoder, ...)` (returning the
    deferred keepalives/submission-retain handle while keeping
    `Compositor::render` as a convenience wrapper for tests) so scene
    compositing and already-implemented `Scaler::encode_into`
    (`rs/moq-scene/src/scale.rs:398-430`) record into one leading
    `wgpu::CommandEncoder` instead of issuing separate `effects.submit()` and
    `Scaler::draw()` submissions.
- **Eliminate per-tick snapshot submit fragmentation & redundant `gpu_copies`
  (`rs/moq-studio/src/engine/program.rs`, `rs/moq-studio/src/engine/export.rs`,
  `rs/moq-studio/src/engine/render.rs`, `rs/moq-studio/src/engine/outputs.rs`)**:
  - `Compositor` renders `program` (and `off_air`) into its own texture targets
    (never directly into an encoder-owned export slot, so a slow or full
    encoder drops only its own frame without starving half-res simulcast or
    dirty-frame texture reuse).
  - Replace the eager per-snapshot `queue.submit` inside
    `export::Tick::snapshot_frame` (`rs/moq-studio/src/engine/export.rs:155-167`)
    and eliminate unnecessary intermediate `FrameTexture` full-frame copies when
    the staged `Exporter` command buffers can read directly from the
    compositor/scaled targets within the same submission (keeping ring-backed
    `FrameTexture` copies only where asynchronous cross-tick worker handoff
    still requires them, and recording any needed copy into the leading
    `CommandEncoder`).
  - On each `program` tick:
    1. Record compositing (`Compositor::encode_into`), shared downscaling
       (`Scaler::encode_into` for both MoQ simulcast rungs and active
       `engine/outputs.rs` egress destinations), and any due preview/thumbnail
       staged readback into one leading `CommandEncoder` and finish it into the
       leading `CommandBuffer`.
    2. Prepare each active rendition (MoQ program rungs, off-air preview when
       demanded, and direct egress destinations) via `Exporter`'s staged
       command-buffer API, collecting its command buffer(s) and unsubmitted
       handle (dropping the unsubmitted handle returns the slot unchanged if
       the tick aborts).
    3. Call `queue.submit(...)` **once** with the leading command buffer
       followed by all export command buffers, retain compositor keepalives on
       the returned `wgpu::SubmissionIndex`, and convert each unsubmitted
       export handle into `Pending` (allowing at most one trailing signal-only
       submit per tick on Linux Vulkan to flush `add_signal_semaphore` timeline
       signals so hardware encoders start on GPU completion without a host
       `device.poll(Wait)` round-trip).
- **Verification**: Add tests verifying one work-carrying `queue.submit()` per
  tick across full + half simulcast rungs and active egress destinations
  (allowing at most one trailing signal-only submit on Linux Vulkan), reduced
  `gpu_copies`, cancel-safe slot return when an export is not submitted,
  encoder backpressure dropping only the full rung without affecting half-res,
  and end-to-end encode output parity. Re-run the mixer benchmark on the same
  hardware GPU host, codec features (`Route::Gpu`), and 1/4/12 source counts as
  the [mixer baseline](/quest/m1/perf/README.md#mixer-baseline), and record the
  after measurements beside it.

## Required

- [moq-video's batched Exporter and GPU-side timeline signaling are pinned](/quest/m1/perf/pin-batched-export.md) - provides staged command-buffer `Exporter` batching and GPU-side Vulkan timeline signaling

## Related

- [Clean up mixer benchmark crate pollution, binary fixture, and measurement bugs](/quest/m1/perf/cleanup-mixer-benchmark.md) - makes the before/after benchmark measurements accurate
- [Report non-blocking GPU frame time and submit count in live health telemetry](/quest/m1/perf/live-gpu-health-telemetry.md) - exposes the resulting submit-count and GPU frame-time drop in live telemetry
