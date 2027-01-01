# [M] Honor catalog video rotation in broadcasts and streaming media clips

## Goal

Propagate normalized clockwise quarter-turn video rotation from
`catalog.video.rotation` through `moq-scene`'s media inspection, layer sizing,
and direct planar compositor path in one unified path for both
`Source::Broadcast` (including live mid-stream rotation-only catalog updates
from turning phone cameras) and streaming `Source::Media` clips (`Import::Stream`:
MKV, WebM, TS, and FLV, where `moq-mux` already populates `catalog.video.rotation`), so
rotated phone broadcasts and clips render upright at their displayed dimensions.

Non-goals: arbitrary non-quarter-turn rotation angles (the catalog normalizes
to the nearest quarter turn), manual rotation controls, or MP4 (regular and
fragmented, both routed through `mp4::Reader` in `rs/moq-scene/src/media.rs:130-136`)
rotation (tracked separately in
[pin-mp4-rotation](/quest/m1/media-quality/pin-mp4-rotation.md) once
`moq-dev/moq#13160` lands).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ split `catalog.video.rotation` rendering out from the upstream `moq` `0.24`
`mp4::Reader` wait so phone guests and MKV/WebM/TS/FLV clips render upright in
`m0` immediately (rejected: keeping all rotation blocked on `moq-dev/moq#13160`
in `m0`; moving all rotation unchanged to `m1`).

Verified current state on `main`:

- Canonical clockwise quarter-turn normalization already exists in the pinned
  `moq/` submodule: `moq/rs/moq-mux/src/container/rotation.rs`
  (`Rotation::from_catalog`, `from_matrix`, `from_roll`) and
  `moq/rs/hang/src/catalog/video/mod.rs` (`Video.rotation: Option<f64>`,
  normalized to `0.0 | 90.0 | 180.0 | 270.0`).
- `rs/moq-scene/src/media.rs`: `Clip` drops `listed.video.rotation` when
  inspecting streaming clips (`Import::Stream`).
- `rs/moq-scene/src/compositor.rs`: `Picture::Frame` rendering and
  `Compositor::picture_size` do not apply or reflect display rotation.
- `rs/moq-scene/src/source.rs`: `Source::Broadcast` ignores
  `catalog.video.rotation` and skips rotation-only catalog updates.

Implementation steps:

1. **Carry normalized rotation on imported pictures (`rs/moq-scene/src/source.rs`,
   `rs/moq-scene/src/media.rs`)**:
   - Normalize `catalog.video.rotation` into a typed quarter-turn enum
     (`0 | 90 | 180 | 270`) on both `Source::Broadcast` and streaming
     `Source::Media` clips (`Import::Stream`), keeping the hook clean so
     [pin-mp4-rotation](/quest/m1/media-quality/pin-mp4-rotation.md) only needs
     to forward `mp4::Track::rotation` into `Clip`'s catalog.
   - Apply mid-stream rotation-only catalog updates live on `Source::Broadcast`
     (without tearing down the decoder) so a turning phone camera updates
     cleanly.
2. **Render upright in the direct planar compositor (`rs/moq-scene/src/compositor.rs`,
   `rs/moq-scene/src/effect.rs`, `rs/moq-scene/src/effect.wgsl`)**:
   - Rotate sampling coordinates in the compositor shader in one unified path
     covering both media clips and `Source::Broadcast`.
   - Ensure `Compositor::picture_size` and crop/fit math observe turned
     display dimensions (swapping width/height for 90°/270°) without
     double-rotating, fitting turned frames inside the layer's existing
     `Item::rect` box rather than stretching.
3. **Tests and docs**:
   - Add fixtures and rendered-pixel + dimension tests covering 0°, 90°,
     180°, 270°, and absent rotation for MKV/WebM streaming clips plus live
     mid-stream `Source::Broadcast` catalog rotation updates.
   - Update `doc/scene-file.md` if any rotation note is affected.

Validation: `just ci` passes (including `render-sw` on Linux).

## Related

- [#510](https://github.com/moq-dev/studio/issues/510) - closed once MP4 rotation also lands
- [pin-mp4-rotation](/quest/m1/media-quality/pin-mp4-rotation.md) - adds `mp4::Track::rotation` for MP4 files (regular and fragmented) once `moq-dev/moq#13160` lands
