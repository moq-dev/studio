# [M] Single-submit fused compositor, downscale, and simulcast export pipeline

## Goal

Every `program` tick in `moq-studio` collects command buffers from scene
compositing (landscape and portrait into `Compositor`'s `OutputRing`),
simulcast downscaling (`moq-scene::Scaler`), and all active encoder exports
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

Today each 8.3 ms tick at 120 fps with Both formats and half-size simulcast
issues up to 7 separate `queue.submit()` calls: `compositor.render` (#1), 2x
`Scaler::scale` (`rs/moq-scene/src/scale.rs:147-189`, each creating a fresh
`TextureView`, `BindGroup`, and `CommandEncoder`, #2–#3), and up to 4x
`Exporter::copy` (`rs/moq-studio/src/engine.rs:3171-3195`, #4–#7), plus
host-blocking `device.poll(Wait)` on Linux Vulkan (`export/vulkan.rs:519`) to
signal the encoder's timeline semaphore.

- **Composable command-buffer recording (`rs/moq-scene/src/compositor.rs`, `scale.rs`)**:
  Expose `Compositor::encode_into(&mut encoder, ...)` and
  `Scaler::encode_into(&mut encoder, ...)` (keeping convenience wrappers where
  tests want them) so compositing and half-size downscaling record into one
  `wgpu::CommandEncoder` whose finished `CommandBuffer` precedes the export
  command buffers. Cache `Scaler`'s source `BindGroup` keyed by texture
  identity.
- **Keep `OutputRing` ownership cleanly decoupled from encoder backpressure (`rs/moq-studio/src/engine.rs`)**:
  `Compositor` continues rendering `program` and `portrait` into its own
  `OutputRing` (never directly into an encoder-owned export slot, so a slow or
  full encoder drops only its own frame without starving preview, virtual
  camera, half-res simulcast, or dirty-frame texture reuse). On each `program`
  tick:
  1. Record compositing and half-size downscaling into one `CommandEncoder`
     and finish it into the leading `CommandBuffer`.
  2. Prepare each active rendition via `Exporter`'s staged command-buffer API,
     collecting its command buffer(s) and unsubmitted handle (dropping the
     unsubmitted handle returns the slot unchanged if the tick aborts).
  3. Call `queue.submit(...)` **once** with the compositing/scaling buffer
     followed by all export command buffers, then convert each unsubmitted
     export handle into `Pending` with the returned `wgpu::SubmissionIndex`
     (allowing at most one trailing signal-only submit per tick on Linux Vulkan
     to flush `add_signal_semaphore` timeline signals so hardware encoders
     start on GPU completion without a host `device.poll(Wait)` round-trip).
- **Verification**: Add tests verifying one work-carrying `queue.submit()` per
  tick across landscape + portrait + simulcast rungs (allowing at most one
  trailing signal-only submit on Linux Vulkan), cached `Scaler` bind groups on
  steady-state ticks, cancel-safe slot return when an export is not submitted,
  encoder backpressure dropping only the full rung without affecting
  preview/vcam/half-res, and end-to-end encode output parity on
  Linux/macOS/Windows.

## Required

- [moq-video's batched Exporter and GPU-side timeline signaling are pinned](/quest/m1/perf/pin-batched-export.md) - provides staged command-buffer `Exporter` batching and GPU-side Vulkan timeline signaling

## Related

- [Direct planar compositing and shared GPU completion](/quest/m1/perf/direct-planar-compositing.md) - removes the remaining per-source ingestion submits so the entire tick is one submit
- [moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md) - pairs with GPU-side timeline signaling for zero-copy AMD encoding
