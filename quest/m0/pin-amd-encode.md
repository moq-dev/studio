# [XS] moq's AMD Vulkan encoder is pinned

## Goal

The `moq` submodule includes moq-video's Vulkan Video encoder for AMD, and a
new show on the maintainer's Radeon starts at 1080p60 on it, with no CPU
round trip.

## Plan

Found 2026-11-25 trying the first launch: VA-API cannot read the canvas on
the GPU, so each frame goes through a CPU readback. A release build timed it
at 14 ms a frame against the 12.5 ms 60 fps budget (`PACE` in
`rs/moq-studio/src/probe.rs`), so the show started at 30 fps.

Decided 2026-11-25 with the maintainer (/quest-plan): ✅ pull moq's AMD
Vulkan encode forward, from its m5 to m3 with the studio as its consumer
(rejected: speeding up the readback route, which stays a CPU round trip;
accepting 30 fps on AMD until then). This machine's RADV (Nix Mesa 26.3,
RDNA2 iGPU) exposes `VK_KHR_video_encode_h264` and `_h265`.

[Pin current moq](/quest/m0/pin-moq.md) brings in moq-video's AMD Vulkan Video
encoder ([6e9e4cb2a3](https://github.com/moq-dev/moq/commit/6e9e4cb2a3)). The
encoder is behind its own moq-video feature, and the studio takes moq-video
without default features, so this quest forwards the feature (beside `vaapi`
in `rs/moq-studio/Cargo.toml`) and turns it on wherever the release builds
turn `vaapi` on. Validate on that desktop with a release build of those
features: a new show's canvas runs at 60 fps, and the probe picked the Vulkan
encoder reading the canvas on the GPU, not the readback route.

## Hosts

- linux - the Radeon is on the maintainer's Fedora desktop

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in moq-video's AMD Vulkan encoder
