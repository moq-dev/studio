# [L] Zero-copy GPU virtual camera sinks on macOS and Linux

## Goal

Enabling the program virtual camera in `moq-studio` performs zero full-frame
PCIe CPU readbacks, zero per-frame 8–33 MB `Vec<u8>` heap allocations, and
zero CPU pixel swizzling on macOS (Metal-to-IOSurface `CVPixelBuffer`) and on
Linux PipeWire (`SPA_DATA_DmaBuf` external Vulkan image export, with a
single-copy pooled fallback when a peer requires `MemFd` or `v4l2loopback`).

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ zero-copy GPU sinks
on both macOS (`CVMetalTextureCache` -> `CVPixelBuffer` IOSurface) and Linux
PipeWire (`SPA_DATA_DmaBuf` external Vulkan export, with single-copy `MemFd`
fallback + GPU RGBA-to-I420 for `v4l2loopback`), plus noting GPU zero-copy in
[Windows virtual camera](/quest/m0/vcam/windows.md) (rejected: deferring
PipeWire `SPA_DATA_DmaBuf` negotiation).

Today `Camera::offer` (`rs/moq-studio/src/vcam.rs:197-220`) runs
`Readback::copy()` (a full-frame PCIe download + its own `queue.submit()`)
inside `engine.state.lock()`; `Readback::Pending::wait` allocates a fresh
8.3–33.2 MB `Vec<u8>` every frame; macOS (`vcam/macos.rs:181,276`) locks an
IOSurface-backed `CVPixelBuffer` and runs a scalar CPU R<->B swap loop;
Linux PipeWire (`vcam/pipewire.rs:124,242`) copies into `Slot::picture` under
a `Mutex` and then again into `MemFd` (4 full-frame copies = 4–16 GB/s at
1080p120/4K120); and `v4l2loopback` (`vcam/v4l2.rs:77`) runs CPU RGBA-to-I420
with another per-frame allocation.

- **macOS (`rs/moq-studio/src/vcam/macos.rs`)**: Render `program` directly
  into the `CVPixelBufferPool`'s IOSurface-backed BGRA textures through
  `CVMetalTextureCache` / `wgpu-hal` (matching `moq-video`'s `export/metal.rs`
  pattern) and enqueue the `CMSampleBuffer` once GPU work completes —
  eliminating CPU readback, `Vec<u8>` allocation, and `bgra()` swizzle.
- **Linux PipeWire (`rs/moq-studio/src/vcam/pipewire.rs`)**: Offer
  `SPA_DATA_DmaBuf` buffers backed by a small pool of exportable Vulkan images
  (same DRM modifier negotiation and explicit/sync-file handoff pattern as
  `moq-video`) ahead of `SPA_DATA_MemFd`. When a consumer negotiates `MemFd`,
  copy directly from a mapped pooled staging buffer into the PipeWire buffer
  without `Readback`'s extra `Vec<u8>` or `Slot::picture` double copy.
- **Linux `v4l2loopback` (`rs/moq-studio/src/vcam/v4l2.rs`)**: Convert
  RGBA-to-I420 on the GPU (or into a reused ring buffer without per-frame
  allocations) before writing to the loopback device.
- **Batching**: Record GPU vcam blits into the program tick's `CommandEncoder`
  outside any UI mutex instead of issuing an isolated `queue.submit()`.
- **Verification**: Verify macOS Camera Extension delivery and PipeWire
  `SPA_DATA_DmaBuf` + `MemFd` fallback delivery (checking zero CPU readback on
  the GPU paths and correct color/orientation on both).

## Hosts

- linux - PipeWire `SPA_DATA_DmaBuf` and `v4l2loopback` verification
- macos - CoreMediaIO Camera Extension Metal/IOSurface verification

## Required

- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes per-scene virtual cameras from `vcam.rs`, `vcam/macos.rs`, `vcam/pipewire.rs`, and `vcam/v4l2.rs` before rewriting sinks for zero-copy GPU delivery
- [Extract rs/moq-studio-v4l2 crate and run v4l2loopback.yml without Nix or CEF](/quest/m0/ci-speed/v4l2-crate-and-ci.md) - extracts `rs/moq-studio-v4l2` so the GPU/pooled v4l2 sink updates the extracted crate rather than conflicting on `vcam/v4l2.rs`

## Related

- [Virtual camera](/quest/m0/vcam/README.md) - shared virtual camera design
- [Windows virtual camera](/quest/m0/vcam/windows.md) - aligned on GPU zero-copy DXGI/NV12 delivery
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - removes the state mutex around `vcam.offer()`
- [Pin current moq](/quest/m0/pin-moq.md) - brings in [moq-dev/moq#13957](https://github.com/moq-dev/moq/pull/13957) (`readback::Pending::wait_into` reusable CPU buffer for `MemFd`/`v4l2` fallback)
- [moq-video's batched Exporter and GPU-side timeline signaling are pinned](/quest/m1/perf/pin-batched-export.md) - planned staged command-buffer `Readback` path in [moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) for batching CPU fallback copies into the tick submit
