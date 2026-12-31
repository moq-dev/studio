# [M] Single-submit fused compositor, downscale, and simulcast export pipeline

## Goal

Every `program` tick in headless `moq-studio` collects command buffers from
scene compositing (`moq-scene::Compositor`), simulcast downscaling
(`moq-scene::Scaler`), and all active encoder exports
(`moq-video::render::Exporter`) into **one work-carrying `queue.submit()`**
(plus at most one trailing signal-only submit per tick on Linux Vulkan for
GPU-side timeline semaphore signaling per `moq`'s batched export design),
eliminating per-rung submit fragmentation, per-frame `Scaler` `BindGroup`
churn, and host-blocking `device.poll(Wait)` synchronization before Vulkan
encoding. `moq-scene` stays strictly UI-free.

Non-goals: single-pass Metal or Vulkan NV12 conversion and `unsafe`
`LoadOp::DontCare` (dropped upstream in
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) /
[moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)), or
rendering directly into encoder-owned export slots.

## Plan

Updated 2026-12-25 (per [moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)):
`moq-video`'s batched `Exporter` returns command buffers (rather than
`Exporter::encode_into(&mut CommandEncoder)`) because Vulkan reused-slot
acquire barriers (`VK_QUEUE_FAMILY_EXTERNAL -> self.family`) must live in a
preceding command buffer before `wgpu` inserts its own layout barriers.

- **Composable command-buffer recording (`rs/moq-scene/src/compositor.rs`, `scale.rs`)**:
  Expose `Compositor::encode_into(&mut encoder, ...)` and
  `Scaler::encode_into(&mut encoder, ...)` (keeping convenience wrappers where
  tests want them) so compositing and half-size downscaling record into one
  `wgpu::CommandEncoder` whose finished `CommandBuffer` precedes the export
  command buffers. Cache `Scaler`'s source `BindGroup` keyed by texture
  identity.
- **Decouple program targets from encoder backpressure (`rs/moq-studio/src/engine/program.rs`, `rs/moq-studio/src/engine/render.rs`, `rs/moq-studio/src/engine/outputs.rs`)**:
  `Compositor` renders `program` into its own texture target (never directly
  into an encoder-owned export slot, so a slow or full encoder drops only its
  own frame without starving half-res simulcast or dirty-frame texture reuse).
  On each `program` tick:
  1. Record compositing and shared downscaling (for both MoQ simulcast rungs
     and active `engine/outputs.rs` egress destinations) into one
     `CommandEncoder` and finish it into the leading `CommandBuffer`.
  2. Prepare each active rendition (MoQ program rungs and direct egress
     destinations) via `Exporter`'s staged command-buffer API, collecting its
     command buffer(s) and unsubmitted handle (dropping the unsubmitted handle
     returns the slot unchanged if the tick aborts).
  3. Call `queue.submit(...)` **once** with the compositing/scaling buffer
     followed by all export command buffers, then convert each unsubmitted
     export handle into `Pending` with the returned `wgpu::SubmissionIndex`
     (allowing at most one trailing signal-only submit per tick on Linux Vulkan
     to flush `add_signal_semaphore` timeline signals so hardware encoders
     start on GPU completion without a host `device.poll(Wait)` round-trip).
- **Verification**: Add tests verifying one work-carrying `queue.submit()` per
  tick across full + half simulcast rungs and active egress destinations
  (allowing at most one trailing signal-only submit on Linux Vulkan), cached
  `Scaler` bind groups on steady-state ticks, cancel-safe slot return when an
  export is not submitted, encoder backpressure dropping only the full rung
  without affecting half-res, and end-to-end encode output parity. Re-run the
  mixer benchmark on the same hardware GPU host, codec features (`Route::Gpu`),
  and 1/4/12 source counts as the baseline from
  [benchmark-gpu-completion-and-baseline](/quest/m1/perf/benchmark-gpu-completion-and-baseline.md),
  and record the after measurements beside the baseline in
  `quest/m1/perf/README.md`.

## Required

- [Split GPU completion from CPU submit in mixer benchmark and record hardware baseline](/quest/m1/perf/benchmark-gpu-completion-and-baseline.md) - establishes split CPU/GPU timing and the pre-refactor hardware GPU baseline before this pipeline change runs
- [moq-video's batched Exporter and GPU-side timeline signaling are pinned](/quest/m1/perf/pin-batched-export.md) - provides staged command-buffer `Exporter` batching and GPU-side Vulkan timeline signaling
