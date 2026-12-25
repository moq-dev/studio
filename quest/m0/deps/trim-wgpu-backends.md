# [S] Trim wgpu to per-platform native backends

## Goal

`moq-studio` and `moq-scene` compile only each platform's native `wgpu` backend
(`vulkan` on Linux, `metal` on macOS, `dx12` on Windows), dropping `gles`
(`glow`, `khronos-egl`, `naga/glsl-out`), cross-OS `naga` shader writers
(`hlsl-out` on Linux/macOS, `spv-out` on Windows/macOS), and `ash` on Windows
(`wgpu-hal`'s `dx12` backend still uses `gpu-allocator/d3d12`).

## Plan

Decided 2026-12-25 (maintainer, /quest-plan): ✅ trim `wgpu` to per-OS native
backends and switch `eframe` from `"wgpu"` to `"wgpu_no_default_features"` once
upstream `moq` drops `wgpu` default features and Studio removes `vello`,
`rune-fx`, and runtime `egui_kittest` (rejected: keeping `wgpu` default
features).

- Update root `Cargo.toml:62` `wgpu` to
  `{ version = "30", default-features = false, features = ["std", "wgsl"] }`
  (adding `parking_lot` only if required by `wgpu-core`) and enable each
  target's single native backend (`vulkan` on Linux, `metal` on macOS, `dx12`
  on Windows) in `rs/moq-scene/Cargo.toml` and `rs/moq-studio/Cargo.toml`.
- Switch `eframe` in `rs/moq-studio/Cargo.toml:57` from `"wgpu"` to
  `"wgpu_no_default_features"` (opting back into only non-WebGL `egui-wgpu`
  features needed on desktop, such as `macos-window-resize-jitter-fix` on
  macOS).
- Ensure `cef`'s `"accelerated_osr"` feature is removed from
  `rs/moq-scene/Cargo.toml:103` (once `browser-zero-copy-ring` removes the last
  `cef::osr_texture_import` caller; `cef/accelerated_osr` otherwise forces
  `wgpu/default` in `cef` builds, including the macOS app bundle).
- Align `Gpu::BACKENDS` in `rs/moq-studio/src/engine.rs:69-72` to the single
  native backend per OS (`VULKAN` on Linux, `METAL` on macOS, `DX12` on
  Windows).
- Verify `cargo tree --locked -p moq-studio -e normal,build -i glow` and
  `-i khronos-egl` print nothing both with default features and with
  `--features cef` on Linux, macOS, and Windows; verify `naga` enables only
  `wgsl-in` plus the host's single output backend (`spv-out`, `msl-out`, or
  `hlsl-out`); and run `just ci`, `just render-sw`, plus a branch dispatch of
  `nightly.yml` (which runs `macos-check.yml`, `windows-build.yml`, and
  `macos.yml` — the individual check/build workflows are `workflow_call`-only).

## Waiting

- moq-dev/moq: trim `wgpu` `default-features = false` in `moq`'s `Cargo.toml`
  ([moq-dev/moq#14048](https://github.com/moq-dev/moq/issues/14048)) and pin
  the updated `moq` commit via `just upgrade-moq`. Check: `moq/Cargo.toml` sets
  `default-features = false` on `wgpu` so Cargo feature unification no longer
  re-enables `wgpu/default` (`gles`, `dx12`, `vulkan`, `metal`) through
  `moq-video`.

## Required

- [Replace Blitz/Vello HTML overlays with a simple native text layer](/quest/m0/prune/drop-blitz-overlays.md) - removes `vello` and `anyrender_vello`, which enable `wgpu/default`
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - removes `rune-fx`, which enables `wgpu/{dx12,metal,vulkan}`
- [Drive --headless without egui_kittest](/quest/m0/deps/headless-without-kittest.md) - removes `egui_kittest` from `[dependencies]`, which enables `wgpu/{gles,dx12,metal,vulkan}` and `eframe/wgpu`
- [Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md) - replaces `cef::osr_texture_import::SharedTextureHandle::import_texture` so `cef`'s `accelerated_osr` feature (which enables `wgpu/default`) can be dropped
