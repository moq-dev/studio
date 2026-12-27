# [M] Honor video rotation in media files and displayed layer sizing

## Goal

Propagate normalized clockwise quarter-turn video rotation from
`catalog.video.rotation` (and `mp4::Track::rotation` once
`moq-dev/moq#13160` lands and `moq/` is bumped) through media inspection, layer
sizing, and upstream `moq_video::render::Renderer` (once `moq-dev/moq#14619`
lands) in one unified path for both media clips and `Source::Broadcast`
(including mid-stream rotation-only catalog updates), so rotated clips and
broadcasts render upright at their displayed dimensions, and remove the
sideways caveat from `README.md:965`.

Non-goals: arbitrary non-quarter-turn rotation angles (the catalog normalizes
to the nearest quarter turn), or adding manual user-facing rotation controls.

## Plan

Verified current gaps on `main`:

- Canonical clockwise quarter-turn normalization already exists upstream in
  `moq/rs/moq-mux/src/container/rotation.rs` (`Rotation::from_catalog`,
  `from_matrix`, `from_roll`) and `moq/rs/hang/src/catalog/video/mod.rs:64-108`
  (`Video.rotation: Option<f64>`, normalized to `0.0 | 90.0 | 180.0 | 270.0`).
- `rs/moq-scene/src/media.rs:43-48, 95-100, 146-163, 192-212`: `Clip` stores
  only `(String, VideoConfig)`, dropping `listed.video.rotation`, and regular
  MP4 files go through `mp4::Reader`, which does not yet expose
  `mp4::Track::rotation`.
- `rs/moq-scene/src/file.rs:81-96`: `file::picture` reports `Picture::Sized`
  from raw `(config.coded_width, config.coded_height)` without swapping width
  and height for 90° and 270° turns.
- `rs/moq-scene/src/compositor.rs:472-475, 711-724`: `Picture::Frame` rendering
  and `Compositor::picture_size` do not apply or reflect display rotation.
- `rs/moq-scene/src/source.rs:1293-1340`: `Source::Broadcast` consumes
  `catalog.video` without propagating `catalog.video.rotation`, and ignores
  catalog updates whose track name and audio presence did not change.
- `README.md:965` currently documents: `"A video turned by its file, as a phone
  held upright records it, plays unturned."`

Implementation steps (once upstream `## Waiting` clears):

1. **Bump `moq/` once upstream lands**:
   - Run `just upgrade-moq` after `moq-dev/moq#13160` exposes
     `mp4::Track::rotation` and `moq-dev/moq#14619` implements clockwise
     quarter-turn rotation in `moq_video::render::Renderer`
     (`moq/rs/moq-video/src/render/renderer.rs`, `shader.wgsl`).
2. **Propagate normalized rotation through `Clip` and media inspection (`rs/moq-scene/src/media.rs`, `rs/moq-scene/src/file.rs`)**:
   - Publish `mp4::Track::rotation` into `Clip`'s catalog `video.rotation` for
     indexed MP4 playback so regular MP4, fragmented MP4, and MKV follow one
     catalog contract, and keep the normalized quarter-turn rotation on `Clip`.
   - Update `file::picture` (`rs/moq-scene/src/file.rs:81-96`) to swap width
     and height for 90° and 270° clockwise rotations so new layers take the
     upright displayed aspect ratio.
3. **Render upright via `moq_video::render::Renderer` for both media clips and `Source::Broadcast` (`rs/moq-scene/src/compositor.rs`, `rs/moq-scene/src/source.rs`)**:
   - Pass normalized `catalog.video.rotation` into `moq_video::render::Renderer`
     in one unified path covering both media clips and `Source::Broadcast`.
   - Update `Source::Broadcast` (`rs/moq-scene/src/source.rs:1293-1340`) so
     mid-stream rotation-only catalog updates apply live to the running source
     (rather than ignoring catalog updates whose track name and audio presence
     did not change), since `moq-video`'s capture updates `video.rotation`
     dynamically as a phone turns.
   - Ensure `Compositor::picture_size` (`rs/moq-scene/src/compositor.rs:472-475`)
     and crop/fit math observe the turned display dimensions and never apply
     rotation twice. When a mid-stream rotation change flips a placed layer's
     aspect ratio (e.g., a phone broadcast turning from 16:9 to 9:16), fit the
     turned picture inside the layer's existing `Item::rect` box (matching the
     fit-inside-box convention in `quest/m0/ux/swap-source-fit.md`) rather than
     stretching it across the old `Item::rect`
     (`rs/moq-scene/src/collection.rs:901-902`).
4. **Tests and docs (`README.md:965`)**:
   - Add fixtures and rendered-pixel + dimension tests covering 0°, 90°, 180°,
     270°, and absent rotation for both MP4 and MKV files plus mid-stream
     `Source::Broadcast` catalog rotation updates, asserting upright pixels,
     displayed dimensions, preserved aspect ratio (fitted inside the existing
     layer box on mid-stream turn), and landscape non-regression.
   - Remove the sideways caveat line at `README.md:965`.

Validation: `just ci` and `just render-sw` pass.

## Waiting

- moq-dev/moq: [moq-mux: fMP4 Muxer (HLS export) and mp4 Reader do not carry video rotation](https://github.com/moq-dev/moq/issues/13160) (`moq/quest/0.24/hls-and-mp4-reader-rotation.md`, or [moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602) seekable MP4 importer) lands `mp4::Track::rotation` on moq's `main`, and Studio bumps the `moq` submodule via `just upgrade-moq`. Check: `moq-dev/moq#13160` is closed and `mp4::Track` exposes `rotation`.
- moq-dev/moq: [moq_video::render::Renderer clockwise quarter-turn rotation](https://github.com/moq-dev/moq/issues/14619) lands on moq's `main` (`moq/rs/moq-video/src/render/renderer.rs`, `shader.wgsl`), and Studio bumps the `moq` submodule via `just upgrade-moq`. Check: `moq-dev/moq#14619` is closed and `moq_video::render::Renderer` applies clockwise quarter-turn rotation.

## Closes

- [#510](https://github.com/moq-dev/studio/issues/510)

## Related

- [A new layer takes its picture's own shape](/quest/m0/ux/source-size.md) - sizes newly added layers from `file::picture` and `picture_size`
- [Swapping a layer's source fits the new picture](/quest/m0/ux/swap-source-fit.md) - fits swapped layers to displayed picture dimensions
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - open PR `#519` also edits `rs/moq-scene/src/media.rs` and `rs/moq-scene/src/source.rs`
