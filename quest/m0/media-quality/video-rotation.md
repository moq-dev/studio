# [M] Honor video rotation in media files and broadcasts

## Goal

Propagate normalized clockwise quarter-turn video rotation from
`catalog.video.rotation` (and `mp4::Track::rotation` once
`moq-dev/moq#13160` lands and `moq/` is bumped) through media inspection,
layer sizing, and upstream `moq_video::render::Renderer` (once
`moq-dev/moq#14619` lands) in one unified path for both media clips and
`Source::Broadcast` (including mid-stream rotation-only catalog updates), so
rotated clips and phone broadcasts render upright at their displayed
dimensions.

Non-goals: arbitrary non-quarter-turn rotation angles (the catalog normalizes
to the nearest quarter turn), or adding manual rotation controls.

## Plan

Verified current gaps on `main`:

- Canonical clockwise quarter-turn normalization already exists upstream in
  `moq/rs/moq-mux/src/container/rotation.rs` (`Rotation::from_catalog`,
  `from_matrix`, `from_roll`) and `moq/rs/hang/src/catalog/video/mod.rs`
  (`Video.rotation: Option<f64>`, normalized to `0.0 | 90.0 | 180.0 | 270.0`).
- `rs/moq-scene/src/media.rs`: `Clip` drops `listed.video.rotation`, and
  regular MP4 files go through `mp4::Reader`, which does not yet expose
  `mp4::Track::rotation`.
- `rs/moq-scene/src/file.rs`: `file::picture` reports `Picture::Sized` from
  raw `(config.coded_width, config.coded_height)` without swapping width and
  height for 90° and 270° turns.
- `rs/moq-scene/src/compositor.rs`: `Picture::Frame` rendering and
  `Compositor::picture_size` do not apply or reflect display rotation.
- `rs/moq-scene/src/source.rs`: `Source::Broadcast` ignores
  `catalog.video.rotation` and skips rotation-only catalog updates.

Implementation steps (once upstream `## Waiting` clears):

1. **Bump `moq/` once upstream lands**:
   - Run `just upgrade-moq` after `moq-dev/moq#13160` exposes
     `mp4::Track::rotation` and `moq-dev/moq#14619` implements clockwise
     quarter-turn rotation in `moq_video::render::Renderer`.
2. **Propagate normalized rotation through `Clip` and media inspection (`rs/moq-scene/src/media.rs`, `rs/moq-scene/src/file.rs`)**:
   - Publish `mp4::Track::rotation` into `Clip`'s catalog `video.rotation`
     for indexed MP4 playback so regular MP4, fragmented MP4, and MKV follow
     one catalog contract.
   - Update `file::picture` to swap width and height for 90° and 270°
     clockwise rotations so new layers adopt the upright displayed aspect
     ratio.
3. **Render upright via `moq_video::render::Renderer` for both media clips and `Source::Broadcast` (`rs/moq-scene/src/compositor.rs`, `rs/moq-scene/src/source.rs`)**:
   - Pass normalized `catalog.video.rotation` into `moq_video::render::Renderer`
     in one unified path covering both media clips and `Source::Broadcast`.
   - Apply mid-stream rotation-only catalog updates live on `Source::Broadcast`
     so a turning phone camera updates cleanly.
   - Ensure `Compositor::picture_size` and crop/fit math observe turned
     display dimensions without double-rotating, fitting turned frames inside
     the layer's existing `Item::rect` box rather than stretching.
4. **Tests and docs**:
   - Add fixtures and rendered-pixel + dimension tests covering 0°, 90°,
     180°, 270°, and absent rotation for both MP4 and MKV files plus
     mid-stream `Source::Broadcast` catalog rotation updates.
   - Update docs to remove any sideways-video caveat.

Validation: `just ci` and `just render-sw` pass.

## Waiting

- moq-dev/moq: [moq-mux: fMP4 Muxer (HLS export) and mp4 Reader do not carry video rotation](https://github.com/moq-dev/moq/issues/13160) (`moq/quest/0.24/hls-and-mp4-reader-rotation.md`, or [moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602) seekable MP4 importer) lands `mp4::Track::rotation` on moq's `main`, and Studio bumps the `moq` submodule via `just upgrade-moq`. Check: `moq-dev/moq#13160` is closed and `mp4::Track` exposes `rotation`.
- moq-dev/moq: [moq_video::render::Renderer clockwise quarter-turn rotation](https://github.com/moq-dev/moq/issues/14619) lands on moq's `main` (`moq/rs/moq-video/src/render/renderer.rs`, `shader.wgsl`), and Studio bumps the `moq` submodule via `just upgrade-moq`. Check: `moq-dev/moq#14619` is closed and `moq_video::render::Renderer` applies clockwise quarter-turn rotation.

## Closes

- [#510](https://github.com/moq-dev/studio/issues/510)

## Related

- [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md) - also edits `rs/moq-scene/src/media.rs` and `rs/moq-scene/src/source.rs`
