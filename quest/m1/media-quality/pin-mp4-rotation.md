# [XS] Pin MP4 video rotation from moq-mux

## Goal

Once `moq-dev/moq#13160` (or `moq-dev/moq#14602`) exposes `mp4::Track::rotation`
on `moq`'s `main`, bump the `moq/` submodule via `just upgrade-moq` and forward
`mp4::Track::rotation` into `Clip`'s catalog `video.rotation` for indexed MP4
playback (`rs/moq-scene/src/media.rs:130-136`, covering both regular and
fragmented MP4 files), so all MP4 files render upright through the same
compositor rotation path as broadcasts and streaming clips.

Non-goals: implementing compositor rotation or broadcast/MKV/WebM/TS/FLV rotation
(owned by
[honor-catalog-video-rotation](/quest/m0/media-quality/honor-catalog-video-rotation.md)),
or parsing MP4 `tkhd` matrices locally inside `studio`.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ isolate the upstream `moq` `0.24` `mp4::Reader` dependency into a tiny
`m1/media-quality` pin quest so broadcast and MKV/WebM/TS/FLV rotation ships in
`m0` immediately without blocking `m0` exit.

Implementation steps (once `## Waiting` clears):

1. **Bump `moq/` via `just upgrade-moq`** once `moq-dev/moq#13160` lands
   `mp4::Track::rotation` on `moq`'s `main`.
2. **Forward `mp4::Track::rotation` (`rs/moq-scene/src/media.rs`)**:
   - Publish normalized `mp4::Track::rotation` into `Clip`'s catalog
     `video.rotation` for `Import::Indexed` playback so regular and fragmented
     MP4 files follow the exact same catalog contract as MKV/WebM/TS/FLV.
3. **Tests**:
   - Add rotated regular MP4 and fragmented MP4 fixtures (90°/180°/270°) and
     rendered-pixel + dimension tests verifying upright output via
     `Compositor::render`.

Validation: `just ci` passes (including `render-sw` on Linux).

## Waiting

- moq-dev/moq: [moq-mux: fMP4 Muxer (HLS export) and mp4 Reader do not carry video rotation](https://github.com/moq-dev/moq/issues/13160) (`moq/quest/0.24/hls-and-mp4-reader-rotation.md`, or [moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602) seekable MP4 importer) lands `mp4::Track::rotation` on moq's `main`, and Studio bumps the `moq` submodule via `just upgrade-moq`. Check: `moq-dev/moq#13160` is closed and `mp4::Track` exposes `rotation`.

## Required

- [Honor catalog video rotation in broadcasts and streaming media clips](/quest/m0/media-quality/honor-catalog-video-rotation.md) - renders `catalog.video.rotation` upright in `moq-scene`

## Closes

- [#510](https://github.com/moq-dev/studio/issues/510)
