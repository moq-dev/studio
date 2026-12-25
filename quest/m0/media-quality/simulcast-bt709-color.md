# [S] Keep BT.709 color space consistent across all simulcast ladder rungs

## Goal

Full-size (1080p/720p) and half-size (540p/360p) simulcast renditions of
Studio's sRGB/BT.709 canvas both convert and signal `Color::BT709`
(`primaries=1, transfer=1, matrix=1, limited`), eliminating visible red/green
hue and saturation jumps when viewers switch ABR rungs across the 576-line
`Color::infer` boundary.

Non-goals: adding HDR program output or changing Studio's internal SDR
canvas color space.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ pin upstream
`moq-video` explicit `Exporter` color support
([moq-dev/moq#14156](https://github.com/moq-dev/moq/issues/14156)) and set
`config.color = Some(moq_video::Color::BT709)` on every simulcast rung in
`rs/moq-studio/src/engine.rs` (rejected: raising the half-size rung floor
above 576p, which disables the half-size rendition on 1080p and 720p
canvases).

Why this matters:

- `rs/moq-studio/src/ladder.rs:41-47` pairs a 1920x1080 canvas with a
  960x540 half-size rung (and 1280x720 with 640x360).
- Because `moq_video::Color::infer` splits at `height <= 576`
  (`moq/rs/moq-video/src/color.rs:106-111`) and `Exporter::settle` currently
  hardcodes `Color::infer(config.size())` (`export.rs:147-154`), `Probe::open`
  (`rs/moq-studio/src/engine.rs:2673`) leaves `config.color = None`.
- As a result, the 1080p/720p rung converts and tags `Color::BT709` while the
  540p/360p rung converts and tags `Color::BT601` (`Primaries::Smpte170m`
  code point 6), causing color-managed players to shift gamut on ABR switches
  and non-color-managed players to decode BT.601 YUV with a BT.709 matrix.

Implementation steps:

1. **Bump `moq` pin** via `just upgrade-moq` once
   [moq-dev/moq#14156](https://github.com/moq-dev/moq/issues/14156) lands on
   `moq`'s `main`.
2. **Pin `Color::BT709` across all canvas rungs (`rs/moq-studio/src/engine.rs`)**:
   - Set `config.color = Some(moq_video::Color::BT709)` when building
     `moq_video::encode::Config` for every program/portrait/recording canvas
     rung (both full and half size).
3. **Tests**:
   - Add a GPU render-sw test exporting and encoding solid red/green/blue
     frames through both the 1080p and 540p ladder rungs, asserting both
     emitted bitstreams carry identical BT.709 Limited SPS VUI code points
     and decode to matching RGB within ±3 code values.

Validation: `just ci` and `just render-sw` pass.

## Waiting

- moq-dev/moq: allow `render::Exporter` to convert into explicit
  `encode::Config::color`
  ([moq-dev/moq#14156](https://github.com/moq-dev/moq/issues/14156)) and pin
  the updated `moq` commit via `just upgrade-moq`. Check:
  `Exporter::new` accepts `config.color = Some(Color::BT709)` at `960x540`
  without returning `Error::Unsupported`.

## Related

- [Downscale half-size simulcast renditions in linear light](/quest/m0/media-quality/linear-simulcast-downscale.md) - eliminates the ~22% darkening on the same half-size rung
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - also interacts with `Exporter` setup in `engine.rs`
