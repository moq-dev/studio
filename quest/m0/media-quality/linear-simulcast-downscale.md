# [S] Downscale half-size simulcast renditions in linear light

## Goal

`moq-scene::Scaler` averages source texels in linear light instead of
gamma-encoded sRGB, eliminating the ~22% darkening of high-contrast fine
detail (thin text, UI borders, foliage, pixel art) on the half-size simulcast
rung while keeping the program canvas and exported textures in `Rgba8Unorm`.
`moq-scene` stays strictly UI-free.

Non-goals: changing canvas compositing or CSS filter blending out of
gamma-encoded space (which `rs/moq-scene/src/compositor.rs:43-45` and
`effect.wgsl:1-5` deliberately keep for CSS/broadcast-switcher parity), or
changing straight-alpha asset upload premultiplication (which
`compositor.rs:1428-1431` and `scaling_bleeds_no_transparent_color` rely on
to avoid transparent-color bleed on bilinear scaling).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, narrowed in
`/quest-review`): ✅ use `wgpu::TextureFormat::Rgba8UnormSrgb` views inside
`Scaler` so hardware decodes sRGB to linear light before bilinear filtering
and encodes linear to sRGB on store into `Scaler::output` (rejected: changing
canvas compositing out of gamma space or uploading PNGs straight-alpha, which
breaks documented CSS/broadcast blend parity and causes transparent-texel
color fringes; changing `Compositor::FORMAT` to `Rgba16Float`, which breaks
`Exporter` and doubles VRAM/bandwidth).

Why this matters:

- `rs/moq-scene/src/scale.rs:24-31` runs a 4-tap bilinear box downscale on
  `Rgba8Unorm` (gamma-encoded sRGB) textures for the half-size simulcast
  rung (960x540 for 1080p, 640x360 for 720p).
- Averaging black (`0.0`) and white (`1.0`) in gamma space produces `0.5`
  sRGB (`0.214` linear light) instead of `0.5` linear (`0.735` sRGB, code
  `187`), visibly darkening crisp text, game HUDs, and fine patterns whenever
  viewers watch the half-size rendition.
- Using `Rgba8UnormSrgb` texture views on the existing `Rgba8Unorm` textures
  leverages fixed-function GPU sRGB decode/encode with zero extra shader ALU
  and keeps `Exporter::copy` and `Readback::copy` untouched (`Rgba8Unorm`).

Implementation steps:

1. **Allow sRGB views on scaled textures (`rs/moq-scene/src/compositor.rs`, `rs/moq-scene/src/scale.rs`)**:
   - Add `wgpu::TextureFormat::Rgba8UnormSrgb` to `view_formats` on
     `Compositor`'s program/portrait output textures and on `Scaler::output`
     (keeping each texture's base format `Rgba8Unorm` so `Exporter` and
     `Readback` continue reading `Rgba8Unorm` unchanged).
   - Build `Scaler`'s render pipeline targeting `Rgba8UnormSrgb`, create
     `Scaler::view` with `format: Some(wgpu::TextureFormat::Rgba8UnormSrgb)`,
     and create the sampled view of `source` in `Scaler::scale` with
     `format: Some(wgpu::TextureFormat::Rgba8UnormSrgb)` (requiring callers
     to include `Rgba8UnormSrgb` in the source texture's `view_formats`).
2. **Tests**:
   - Add a GPU test in `rs/moq-scene/src/scale.rs` downscaling a 1-px
     black/white checkerboard texture through `Scaler` and asserting the mean
     output sRGB code is `187 ± 2` (`0.5^(1/2.2)`), not `128`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Keep BT.709 color space consistent across all simulcast ladder rungs](/quest/m0/media-quality/simulcast-bt709-color.md) - eliminates the BT.601/BT.709 hue shift on the same half-size rung
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - also updates `rs/moq-scene/src/scale.rs` to record into a caller `CommandEncoder`
