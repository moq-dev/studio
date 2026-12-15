# [S] The studio builds on released wgpu

## Goal

The root `Cargo.toml` has no `[patch.crates-io]` for the wgpu crates: a wgpu
release carries the `Surface::configure` fix, and the studio's wgpu (and egui,
if the release is a new major) is bumped to it. The startup repro in
[moq-dev/studio#130](https://github.com/moq-dev/studio/pull/130) still shows
0 crashes in 30 or more lavapipe launches.

## Plan

[moq-dev/studio#130](https://github.com/moq-dev/studio/pull/130) patches
wgpu-core 30.0.1 from branch `surface-configure-race` of
[moq-dev/wgpu](https://github.com/moq-dev/wgpu/tree/surface-configure-race):
`Surface::configure` locks `Device::command_indices`, as `Queue::present`
does, then waits for the last submission and runs the hal configure under it.
Before, a submit from the compositor or encoder during configure's wait made
it fail with `GpuWaitTimeout`, and nothing kept a submit or present off the
hal configure's `vkDeviceWaitIdle`.

egui keeps rendering through wgpu on the shared device, so the upstream fix is
the real one. wgpu's suite has no native surface, so the fork's commit carries
no test; the studio's repro is the evidence.

Decided 2026-11-19 (maintainer, /quest-complete): ✅ wait on
[gfx-rs/wgpu#10675](https://github.com/gfx-rs/wgpu/pull/10675), another
author's PR that takes `command_indices` around the HAL surface configure and
unconfigure and the queue's drop, the race the fork fixes (rejected: opening
our own PR from `surface-configure-race`). It merged on
2026-11-20 UTC. If the release that carries it still crashes the startup repro,
open the fork's remaining change upstream then.

wgpu 31.0.0 (2026-12-04) carries it; no 30.x release does. Drop the whole
`[patch.crates-io]` block, bump `wgpu` to 31, egui and eframe to the release
built on it, and the moq gitlink to a moq `main` on wgpu 31, in one PR: every
wgpu type is shared across them, so none can move alone.

## Waiting

- emilk/egui: release egui-wgpu and eframe on wgpu 31. egui-wgpu 0.38.0
  (2026-12-01, the newest) still requires `wgpu ^30`; the bump is open as
  [emilk/egui#9018](https://github.com/emilk/egui/pull/9018). Check: the
  newest egui-wgpu on crates.io depends on `wgpu ^31`.
- moq-dev/moq: bump the workspace `wgpu = "30"` to 31
  ([moq-dev/moq#10830](https://github.com/moq-dev/moq/issues/10830)), so
  moq-video's textures stay the studio's type. Check: `wgpu` in moq `main`'s
  root `Cargo.toml` reads 31, then `just upgrade-moq` here.
