# [M] Single-submit fused compositor, downscale, and simulcast export pipeline

## Goal

Every `program` tick in `moq-studio` records scene compositing (landscape and
portrait into `Compositor`'s `OutputRing`), simulcast downscaling
(`moq-scene::Scaler`), and all active encoder exports
(`moq-video::render::Exporter`) into **one `wgpu::CommandEncoder` and one
`queue.submit()`**, eliminating per-rung submit fragmentation, redundant
multi-pass Metal/DX12 conversions, per-frame `BindGroup` churn, `LoadOp::Clear`
before full-screen blits, and host-blocking `device.poll(Wait)` synchronization
before encoding. `moq-scene` stays strictly UI-free.

## Plan

Today each 8.3 ms tick at 120 fps with Both formats and half-size simulcast
issues up to 7 separate `queue.submit()` calls: `compositor.render` (#1), 2x
`Scaler::scale` (`rs/moq-scene/src/scale.rs:147-189`, each creating a fresh
`TextureView`, `BindGroup`, `CommandEncoder`, and `LoadOp::Clear(BLACK)`
before a full-screen triangle, #2–#3), and up to 4x `Exporter::copy`
(`rs/moq-studio/src/engine.rs:3171-3195`, #4–#7), plus host-blocking
`device.poll(Wait)` on Linux Vulkan (`export/vulkan.rs:519`) to signal the
encoder's timeline semaphore.

- **Composable `CommandEncoder` API (`rs/moq-scene/src/compositor.rs`, `scale.rs`)**:
  Expose `Compositor::encode_into(&mut encoder, ...)` and
  `Scaler::encode_into(&mut encoder, ...)` (keeping convenience wrappers where
  tests want them). Switch `Scaler` to `LoadOp::DontCare` and cache its source
  `BindGroup` keyed by texture identity.
- **Keep `OutputRing` ownership cleanly decoupled from encoder backpressure (`rs/moq-studio/src/engine.rs`)**:
  `Compositor` continues rendering `program` and `portrait` into its own
  `OutputRing` (never directly into an encoder-owned export slot, so a slow or
  full encoder drops only its own frame without starving preview, virtual
  camera, half-res simulcast, or dirty-frame texture reuse). Open one
  `wgpu::CommandEncoder` per tick on the `program` thread; record compositing,
  half-res downscales (or fused downsample + single-pass NV12 export), and all
  active `Exporter::encode_into` passes into the same encoder; submit once
  with GPU-side timeline signaling so encoders start immediately on GPU
  completion without a CPU fence round-trip.
- **Verification**: Add tests verifying one `queue.submit()` per tick across
  landscape + portrait + simulcast rungs, cached bind groups on steady-state
  ticks, encoder backpressure dropping only the full rung without affecting
  preview/vcam/half-res, and end-to-end encode output parity on
  Linux/macOS/Windows.

## Required

- [moq-video's batched Exporter, GPU-side timeline signaling, and pooled Readback are pinned](/quest/m1/perf/pin-batched-export.md) - provides `Exporter::encode_into`, single-pass NV12 export, and GPU-side timeline signaling

## Related

- [Direct planar compositing and shared GPU completion](/quest/m1/perf/direct-planar-compositing.md) - removes the remaining per-source ingestion submits so the entire tick is one submit
- [moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md) - pairs with GPU-side timeline signaling for zero-copy AMD encoding
