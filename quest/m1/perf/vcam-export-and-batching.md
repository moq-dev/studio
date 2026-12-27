# [L] Export PipeWire camera frames and batch camera work with the program

## Goal

PipeWire readers that support DMA-BUF receive Vulkan images without CPU
readback. MemFd readers get one copy from mapped staging into their buffer.
On Linux and macOS the camera adds no work-carrying queue submission to the
program tick. macOS renders directly into the IOSurface without a separate
snapshot copy. A slow camera drops its own frames without stalling the UI,
preview or encoders.

## Plan

[Studio PR #546](https://github.com/moq-dev/studio/pull/546) covers the Metal
IOSurface handoff, reusable Linux readback and I420 storage, and PipeWire
buffer swaps. The maintainer recorded the scope split on 2026-12-27 in
[the PR decision comment](https://github.com/moq-dev/studio/pull/546#issuecomment-8125010192).

- Land any missing Vulkan export, mapped readback and completion APIs with
  tests in `moq-dev/moq` first. Pin them from upstream main in a separate
  Studio PR using `just upgrade-moq`.
- Negotiate DRM formats and modifiers with PipeWire. Offer `SPA_DATA_DmaBuf`
  only for images the producer can export. Bound the pool by negotiated
  buffers, signal producer completion and wait for consumer release before
  reusing an image. For `SPA_DATA_MemFd`, copy rows from pooled mapped staging
  directly into the dequeued buffer, respecting stride without a temporary
  RGBA vector or picture slot copy.
- Prepare camera command buffers alongside the program outputs outside the UI
  lock. On macOS reserve a pixel buffer before submission and encode the BGRA
  draw from the current program texture, removing both the snapshot and its
  submission. Retain each destination through GPU completion before publishing
  it. Return unused slots when a tick is cancelled.
- Verify both PipeWire negotiations and the macOS Camera Extension with
  asymmetric color patterns, resize, slow readers and disconnects. Trace
  copies and queue submissions with the camera on and off. Check frame time
  and encoder load, including when a consumer holds every available slot.

## Hosts

- linux - Vulkan DMA-BUF and MemFd delivery to PipeWire clients
- macos - Metal and IOSurface delivery through the Camera Extension

## Required

- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - supplies the program tick submission and completion handoff

## Related

- [Virtual camera](/quest/m0/vcam/README.md) - platform backends and shared behavior
- [moq-video's batched Exporter and GPU-side timeline signaling are pinned](/quest/m1/perf/pin-batched-export.md) - tracks the upstream staged export and readback dependency
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - owns camera and program texture lifetimes on the render thread
- [The macOS virtual camera reaches apps on a Mac](/quest/m1/try-vcam-macos.md) - signed extension verification
