# [L] Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback

## Goal

CEF browser sources in `rs/moq-scene/src/browser/` import shared GPU textures
into a pre-allocated per-page texture ring without per-frame `wgpu::Texture`
allocations or synchronous `device.poll(Wait)` stalls, acknowledge paints from
a non-blocking GPU completion callback without violating CEF's paint-buffer
lifetime contract, composite popups directly in `moq-scene`, and deliver
CPU-fallback updates over shared memory with dirty rectangles. `moq-scene`
stays strictly UI-free.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ studio-owned
DMA-BUF/IOSurface import into a pre-allocated 2-slot per-page texture ring +
non-blocking GPU completion acks + `memfd`/POSIX-shm dirty-rect CPU fallback +
direct-quad popups (rejected: zero-copy direct lease holding CEF swapchain
buffers across compositor ticks; keeping `cef`'s blocking `import_texture`).

Today `browser/import.rs` calls
`cef::osr_texture_import::SharedTextureHandle::import_texture`, which creates
a brand-new `wgpu::Texture` every frame, submits 3 command buffers, and blocks
the single `browser-events` thread on `device.poll(Wait)`;
`browser/layers.rs:115-193` allocates another full-page texture + uniform
buffer + copy + submit every frame while a popup is open; and the CPU fallback
ignores `_dirty_rects` and copies full BGRA frames 6 times over a Unix stream
socket.

- **GPU texture ring & lifetime soundness (`rs/moq-scene/src/browser/import.rs`, `run.rs`, `host.rs`, `protocol.rs`)**:
  Replace `cef`'s `import_texture` with direct studio-side DMA-BUF (Linux
  Vulkan) and IOSurface (macOS Metal) import (reusing the same `wgpu-hal`
  external-texture import pattern as `moq-video`), copying into a
  pre-allocated 2-slot per-page `wgpu::Texture` ring (zero per-frame
  `wgpu::Texture` allocations and zero `device.poll(Wait)` calls).
  Per CEF's `OnAcceleratedPaint` contract (`cef_render_handler.h` /
  `osr_texture_import/mod.rs:4`), CEF may reuse the loaned DMA-BUF/IOSurface
  as soon as `on_accelerated_paint` returns: therefore `Shared::paint` must
  keep `on_accelerated_paint` blocked until the GPU copy reading that loaned
  surface completes (or copy into a helper-owned exportable ring inside the
  callback before returning). On the studio side, submit the GPU copy and send
  `Command::Painted` from a non-blocking `queue.on_submitted_work_done`
  callback so `browser-events` never stalls on `device.poll(Wait)` while
  servicing other IPC messages.
- **Direct-quad popup compositing (`layers.rs`, `compositor.rs`)**: Delete
  `Layers::over`'s per-frame full-page copy pass. Deliver
  `(view_texture, Option<(popup_texture, rect)>)` from the browser source and
  draw the popup as a second quad directly inside `moq-scene`'s main pass.
- **Shared-memory + dirty-rect CPU fallback (`host.rs`, `protocol.rs`, `mod.rs`)**:
  Replace full-frame `postcard` pixel copies over the Unix socket with a
  per-page `memfd`/POSIX-shm double buffer carrying `dirty_rects`, uploading
  only changed rectangles via `queue.write_texture` into a persistent page
  texture.
- **Verification**: Add unit/integration tests covering ring slot reuse,
  `OnAcceleratedPaint` buffer lifetime preservation until copy completion,
  popup quad placement/clipping, dirty-rect shm upload, and verify zero
  per-frame texture allocations / zero `device.poll(Wait)` calls in the GPU
  import path.

## Related

- [Browser sources on macOS and Windows](/quest/m0/browser-source/README.md) - shared CEF helper architecture
- [Browser sources on Windows](/quest/m0/browser-source/windows.md) - Windows D3D11 shared handle should follow this same ring and async ack protocol
