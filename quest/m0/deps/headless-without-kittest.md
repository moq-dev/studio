# [S] Drive --headless without egui_kittest

## Goal

`moq-studio --headless` drives `Window` off-screen directly through
`egui::Context` and `eframe::egui_wgpu::Renderer`, moving `egui_kittest`
strictly to `[dev-dependencies]` so production and Windows builds drop
`egui_kittest`, `kittest`, duplicate `accesskit_consumer 0.35`, and
`egui_kittest`'s forced `wgpu` backend features.

## Plan

Decided 2026-12-25 (maintainer, /quest-plan): ✅ replace `egui_kittest::Harness`
in `rs/moq-studio/src/control/headless.rs` with direct `egui::Context::run` +
`eframe::egui_wgpu::Renderer` and move `egui_kittest` to `[dev-dependencies]`
(rejected: gating `--headless` behind an opt-in Cargo feature off in `release`;
moving `egui_kittest` to `cfg(unix)` only; dropping). `--headless` stays
available on all Unix builds while removing a test harness crate (and its
duplicate `accesskit_consumer 0.35` and forced `wgpu/{gles,dx12,vulkan}`) from
every shipped binary.

- Replace `egui_kittest::Harness` in `rs/moq-studio/src/control/headless.rs`
  with a direct off-screen driver using `egui::Context`, `eframe::App::{logic,
  ui}`, and `eframe::egui_wgpu::Renderer` on the existing `RenderState`:
  - Keep `egui::Context` accesskit updates enabled so `--control` continues
    inspecting and clicking widgets by accessibility tree.
  - Render to an off-screen wgpu texture only when a screenshot is requested,
    preserving the current lazy-render, clipboard-relay, `ViewportCommand::Close`,
    and 60 Hz repaint-scheduling behavior.
- Move `egui_kittest = { version = "0.36", features = ["eframe", "wgpu"] }` from
  `[dependencies]` (`rs/moq-studio/Cargo.toml:63`) to `[dev-dependencies]`
  (`shots.rs` and unit tests remain unchanged).
- Verify `cargo tree --locked -p moq-studio -e normal,build -i kittest` prints
  nothing on Linux, macOS, and Windows, and run `just ci` plus `just render-sw`
  (covering the `control` integration test binary).

## Related

- [Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md) - unblocked once `egui_kittest` stops forcing `wgpu/gles` in `[dependencies]`
