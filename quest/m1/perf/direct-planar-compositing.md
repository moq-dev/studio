# [L] Direct planar compositing and shared GPU completion in moq-scene

## Goal

`moq-scene` samples `moq-video` frames (`NV12`, `I420`, and packed `Rgba`
DMA-BUF/IOSurface GPU planes on Linux/macOS, and CPU planes via
`render::Upload` on Windows/software decode) directly inside its single
compositor render pass with zero per-source intermediate `Rgba8Unorm` textures,
zero per-source `queue.submit()` calls, and zero per-source Linux
`moq-video-gpu-completion` OS threads. `moq-scene` remains strictly UI-free.

Non-goals: direct Windows D3D11 GPU texture import (`moq_video::render::Importer`
at `4484fc0527` returns `Error::Unsupported` for `Surface::Texture` and uses
`Output::Cpu` on Windows; D3D11 GPU import is tracked separately upstream in
`moq-dev/moq`'s `quest/0.24/render-d3d11.md`).

## Plan

Updated 2026-12-25 (per [moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)
and landed [moq-dev/moq#13961](https://github.com/moq-dev/moq/pull/13961)):
aligned with the merged `moq_video::render::{Importer, Imported, Upload,
Conversion, Keepalive}` API (`Importer::retain` on the shared completion
worker rather than `queue.on_submitted_work_done`, which only fires on
subsequent submits/polls and leaks PipeWire buffers while idle).

Today every video `Layer` in `rs/moq-scene/src/compositor.rs:1426-1443` owns a
separate `moq_video::render::Renderer` (duplicating shader/pipelines + a
full-res `Rgba8Unorm` texture: 8.3 MB @ 1080p / 33.2 MB @ 4K), runs a
full-screen YUV-to-RGBA (or RGBA-to-RGBA) pass with its own `queue.submit()`,
and spawns a Linux `moq-video-gpu-completion` thread calling `device.poll(Wait)`
per frame. At 40 sources and 120 fps that creates 4,800 `vkQueueSubmit`s/sec,
80–318 GB/s of redundant intermediate VRAM bandwidth, and 332 MB–1.33 GB of
intermediate VRAM.

- **Shared `Importer` with per-layer `Upload`**: Replace per-layer
  `moq_video::render::Renderer` with one shared `moq_video::render::Importer`
  owned by `Compositor`, passing a per-`Layer` `moq_video::render::Upload` for
  CPU frames (so two CPU-decoded webcams in the same single-submit tick never
  overwrite each other's upload textures before the draw executes). Store the
  `Imported` plane `wgpu::TextureView`s, `Layout` (`Rgba` / `Nv12` / `I420`),
  `Color`, and optional opaque cloneable `Keepalive` per visible `Layer`.
- **Planar sampling in `effect.wgsl` / `effect.rs`**: Add planar input
  variants (`Nv12` 2-plane and `I420` 3-plane alongside `Rgba` 1-plane) to
  `moq-scene`'s compositor shaders, reusing `moq_video::render::Conversion`
  (`to_bytes()` + `Conversion::WGSL` exposing `MoqConversion` and
  `moq_yuv_to_rgb`) so YUV-to-RGB color conversion happens in-register during
  the single compositing draw (before color/chroma-key/shape filters) with zero
  intermediate RGBA render pass.
- **Multi-tick keepalive lifetime & shared completion worker**: A 30 fps
  PipeWire or decoder frame is sampled across multiple 120 fps compositor
  ticks; each `Layer` retains its current frame's `Keepalive` handle until a
  newer frame replaces it (or the layer clears/drops), AND after each
  compositor `queue.submit()`, clone the sampled frames' `Keepalive` handles
  and pass them to `Importer::retain(submission, keepalives)` (which tracks
  completion on the importer's single shared Linux `device.poll(Wait)` worker).
  Thus a producer buffer is returned to PipeWire or the decoder only after
  *both* the layer has moved on and every submit that sampled it has finished,
  eliminating per-source completion threads without tearing or idle buffer
  leaks.
- **Verification**: Compare rendered output against existing color-space
  (BT.601/BT.709, limited/full range) and NV12/I420/RGBA pixel tests, add a
  multi-layer CPU-upload test (two simultaneous I420 layers in one submit) and
  a multi-tick keepalive test (30 fps source on 120 fps ticks verifying
  keepalive stays held across repeated ticks), and verify zero per-source
  `queue.submit()` calls and zero intermediate RGBA textures at 10+ concurrent
  video sources.

## Required

- [moq-video's direct planar GPU import and shared completion are pinned](/quest/m1/perf/pin-planar-import.md) - brings in [moq-dev/moq#13961](https://github.com/moq-dev/moq/pull/13961) (`render::Importer`, `Imported`, `Upload`, `Conversion`, and `Importer::retain`)
- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - trims `effect.rs` and `effect.wgsl` first so planar sampling is not wired into deleted shader paths
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - removes `Matte::start` and `dark::Probe::step` consumers of each layer's intermediate RGBA texture from `compositor.rs`

## Related

- [Visibility-first source pull, cross-frame dirty caching, and zero-copy portrait resolution](/quest/m1/perf/lazy-source-pull-and-dirty-cache.md) - ensures off-air sources are not imported at all
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - folds the remaining export/scale command buffers into the same single tick `queue.submit()`
