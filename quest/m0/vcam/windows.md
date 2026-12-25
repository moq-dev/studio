# [M] Windows virtual camera

## Goal

On Windows 11, the studio registers the program as a session-lifetime
camera through `MFCreateVirtualCamera`, backed by a software camera source.
Apps list it as a camera while the studio runs.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): avoid adding a new
full-frame CPU readback + pixel swizzle bottleneck on Windows. Deliver
GPU-resident DXGI / NV12 textures (`IMFDXGIBuffer` / `MFCreateDXGISurfaceBuffer`)
directly into Media Foundation where the virtual camera source accepts them;
if a software buffer is required, convert to NV12 on the GPU and reuse a
pooled staging buffer instead of allocating a fresh RGBA `Vec<u8>` per frame.

## Required

- [Studio on Windows](/quest/m0/app-windows.md) - the studio running on Windows

## Related

- [Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md) - aligns macOS and Linux virtual cameras on zero-copy GPU output
