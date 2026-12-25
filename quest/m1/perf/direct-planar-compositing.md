# [L] Direct planar compositing and shared GPU completion in moq-scene

## Goal

`moq-scene` samples `moq-video` frames (`NV12`, `I420`, and packed `Rgba`
DMA-BUF/IOSurface/D3D11/CPU planes) directly inside its single compositor
render pass with zero per-source intermediate `Rgba8Unorm` textures, zero
per-source `queue.submit()` calls, and zero per-source Linux
`moq-video-gpu-completion` OS threads. `moq-scene` remains strictly UI-free.

## Plan

Today every video `Layer` in `rs/moq-scene/src/compositor.rs:1426-1443` owns a
separate `moq_video::render::Renderer` (duplicating shader/pipelines + a
full-res `Rgba8Unorm` texture: 8.3 MB @ 1080p / 33.2 MB @ 4K), runs a
full-screen YUV-to-RGBA (or RGBA-to-RGBA) pass with its own `queue.submit()`,
and spawns a Linux `moq-video-gpu-completion` thread calling `device.poll(Wait)`
per frame. At 40 sources and 120 fps that creates 4,800 `vkQueueSubmit`s/sec,
80–318 GB/s of redundant intermediate VRAM bandwidth, and 332 MB–1.33 GB of
intermediate VRAM.

- **Shared `Importer` with per-layer CPU upload planes**: Replace per-layer
  `moq_video::render::Renderer` with shared pipeline/platform import state
  from `moq_video::render::Importer`, while keeping CPU-frame upload plane
  textures (`Y`/`U`/`V`) owned per `Layer` (so two CPU-decoded webcams in the
  same single-submit tick never overwrite each other's upload textures before
  the draw executes). Store imported plane views, plane layout (`Rgba` /
  `Nv12` / `I420`), color-conversion matrix/range, and `Arc<Keepalive>` per
  visible `Layer`.
- **Planar sampling in `effect.wgsl` / `effect.rs`**: Add planar input
  variants (`Nv12` 2-plane and `I420` 3-plane alongside `Rgba` 1-plane) to
  `moq-scene`'s compositor shaders so YUV-to-RGB color conversion happens
  in-register during the single compositing draw (before color/chroma-key/shape
  filters) with zero intermediate RGBA render pass.
- **Multi-tick keepalive lifetime & single batched completion**: A 30 fps
  PipeWire or decoder frame is sampled across multiple 120 fps compositor
  ticks; each `Layer` must retain its current frame's `Arc<Keepalive>` until a
  newer frame replaces it (or the layer clears/drops), AND each compositor
  `queue.submit()` clones the sampled frames' `Arc<Keepalive>`s into the
  single shared GPU completion callback (`queue.on_submitted_work_done` /
  single shared poller). Thus a producer buffer is returned to PipeWire or the
  decoder only after *both* the layer has moved on and every submit that
  sampled it has finished, eliminating per-source completion threads without
  tearing.
- **Verification**: Compare rendered output against existing color-space
  (BT.601/BT.709, limited/full range) and NV12/I420/RGBA pixel tests, add a
  multi-layer CPU-upload test (two simultaneous I420 layers in one submit) and
  a multi-tick keepalive test (30 fps source on 120 fps ticks verifying
  keepalive stays held across repeated ticks), and verify zero per-source
  `queue.submit()` calls and zero intermediate RGBA textures at 10+ concurrent
  video sources.

## Required

- [moq-video's direct planar GPU import and shared completion are pinned](/quest/m1/perf/pin-planar-import.md) - provides the shared `Importer`, planar `TextureView`s, and batched `Keepalive` completion API

## Related

- [Visibility-first source pull, cross-frame dirty caching, and zero-copy portrait resolution](/quest/m1/perf/lazy-source-pull-and-dirty-cache.md) - ensures off-air sources are not imported at all
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - folds the remaining export/scale submits into the same single tick `CommandEncoder`
