# [S] Pin HDR (PQ/HLG) tone-mapping and BT.2020 gamut conversion from moq-video

## Goal

HDR (PQ/HLG) and wide-gamut BT.2020 video sources (remote MoQ broadcasts and
media files) render with accurate SDR brightness, contrast, and BT.709 color
in `moq-scene` instead of appearing washed-out, milky gray, and desaturated.

Non-goals: outputting HDR program streams (Studio composites and exports SDR
BT.709), or re-implementing PQ/HLG shaders inside `studio` (color conversion
belongs upstream in `moq-dev/moq` per `AGENTS.md`).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ implement HDR
tone-mapping and BT.2020 gamut conversion upstream inside
`moq_video::render::Conversion` / `Renderer`
([moq-dev/moq#14157](https://github.com/moq-dev/moq/issues/14157)) and verify
it end-to-end in `moq-scene` on pin bump (rejected: adding duplicate PQ/HLG
shader code in `moq-scene`, which diverges from `moq-video`'s `Renderer` and
upcoming `Conversion::WGSL` direct planar compositing).

Why this matters:

- `moq-video`'s decoder already parses `Transfer::Pq`, `Transfer::Hlg`, and
  `Primaries::Bt2020` from H.264/H.265 VUI and AV1/VP9 catalogs, but
  `moq_video::render::Conversion` (`color.rs` / `color.wgsl`) ignores
  `transfer` and `primaries`, clamping raw PQ/HLG BT.2020 values straight
  into Studio's SDR `Rgba8Unorm` canvas.

Implementation steps:

1. **Bump `moq` pin** via `just upgrade-moq` once
   [moq-dev/moq#14157](https://github.com/moq-dev/moq/issues/14157) lands on
   `moq`'s `main` (fixing any minor `Conversion` API changes if
   `direct-planar-compositing.md` has already landed).
2. **Tests**:
   - Add a `moq-scene` GPU render-sw test feeding synthetic `I420` frames
     tagged `(Matrix::Bt2020, Primaries::Bt2020, Transfer::Pq)` and
     `Transfer::Hlg` (100-nit reference white and saturated red) through
     `Compositor::render`, asserting the composed SDR canvas matches expected
     SDR white and BT.709 red rather than milky gray (~0.51 code value).

Validation: `just ci` and `just render-sw` pass.

## Waiting

- moq-dev/moq: tone-map HDR (PQ/HLG) and convert BT.2020 primaries in
  `moq_video::render::Conversion` / `Renderer`
  ([moq-dev/moq#14157](https://github.com/moq-dev/moq/issues/14157)) and pin
  the updated `moq` commit via `just upgrade-moq`. Check:
  `moq/rs/moq-video/src/render/color.rs` and `color.wgsl` apply PQ/HLG EOTF,
  BT.2020 -> BT.709 primaries conversion, and SDR tone-mapping.

## Related

- [Direct planar compositing and shared GPU completion](/quest/m1/perf/direct-planar-compositing.md) - consumes `moq_video::render::Conversion::WGSL` directly in `effect.wgsl`
