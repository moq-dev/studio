# [M] Pin current moq

## Goal

The `moq` submodule is on current `main`, carrying the landed AAC, filter,
dial-policy, Vulkan encode, MP4, playout, planar GPU import, readback reuse,
and `wgpu` backend-trim work.

## Plan

Decided 2026-12-24 (maintainer, /quest-import): ✅ consolidate the overdue
`moq` submodule bump into one pin quest, deleting `pin-aac-encode`,
`pin-audio-filters`, and `pin-egress-dial`, wiring
[moq's AMD Vulkan encoder is pinned](/quest/m0/pin-amd-encode.md) and
[Regular MP4 playback via moq-mux](/quest/m0/pin-mp4-import.md) onto this pin,
and closing [moq-dev/studio#383](https://github.com/moq-dev/studio/pull/383)
(rejected: repurpose PR #383; keep separate pin quests).

Studio's `moq` pin is ~2,452 commits behind `moq-dev/moq`'s `main`, and Studio
builds directly from the `moq` submodule via path dependencies in root
`Cargo.toml` (no crates.io release is needed).

Advance the submodule with `just upgrade-moq` and fix any broken `moq` APIs
and tests in the same PR. Closed PR
[moq-dev/studio#383](https://github.com/moq-dev/studio/pull/383) has useful API
migration commits as a reference. Note that `moq` reverted capture listing
13 hours after landing it
([277cfd6dbb](https://github.com/moq-dev/moq/commit/277cfd6dbb)), so capture
listing stays parked upstream in `quest/0.23/capture-list.md`.

Landed upstream `moq` work carried by this bump:

- AudioToolbox AAC encode:
  [82b50d4111](https://github.com/moq-dev/moq/commit/82b50d4111)
- Media Foundation AAC encode:
  [ddf1b57909](https://github.com/moq-dev/moq/commit/ddf1b57909)
- `moq-audio` filter chain:
  [518f6fdd6b](https://github.com/moq-dev/moq/commit/518f6fdd6b)
- RTMPS `tcUrl`:
  [4de720cfec](https://github.com/moq-dev/moq/commit/4de720cfec)
- WebRTC dial policy:
  [f99a3f4fde](https://github.com/moq-dev/moq/commit/f99a3f4fde)
- Vulkan Video encode on AMD:
  [6e9e4cb2a3](https://github.com/moq-dev/moq/commit/6e9e4cb2a3)
- MP4 import in `moq-mux`:
  [f1cb6a15d0](https://github.com/moq-dev/moq/commit/f1cb6a15d0)
- `moq_audio::playout`:
  [moq-dev/moq#11030](https://github.com/moq-dev/moq/pull/11030) (merged
  2026-12-08)
- Windows Media Foundation export-adapter selection:
  [ea1c225161](https://github.com/moq-dev/moq/commit/ea1c225161)
- Windows WASAPI system audio loopback:
  [4f5880452f](https://github.com/moq-dev/moq/commit/4f5880452f)
- `moq_video::render::Importer` direct planar GPU import and shared completion:
  [moq-dev/moq#13961](https://github.com/moq-dev/moq/pull/13961)
  ([4484fc0527](https://github.com/moq-dev/moq/commit/4484fc0527))
- `moq_video::render::readback::Pending::wait_into` CPU readback buffer reuse:
  [moq-dev/moq#13957](https://github.com/moq-dev/moq/pull/13957)
  ([39898e0480](https://github.com/moq-dev/moq/commit/39898e0480))
- `wgpu` `default-features = false` in `moq/Cargo.toml`:
  [moq-dev/moq#14066](https://github.com/moq-dev/moq/pull/14066)
  ([1b80701a20](https://github.com/moq-dev/moq/commit/1b80701a20))
