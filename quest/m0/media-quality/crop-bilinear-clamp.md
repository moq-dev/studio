# [S] Clamp bilinear crop sampling half a texel inside draw.valid

## Goal

Cropped layers (`item.crop`, portrait auto-crop) never bleed 1-texel colored
or black seams from cropped-out neighbor pixels across `draw.valid`
boundaries (whether unscaled, upscaled, or blurred). `moq-scene` stays
strictly UI-free.

Non-goals: modifying blur pyramid halving (`Effects::pass` in
`rs/moq-scene/src/effect.rs:1157-1180` already maps `FULL`/`UNIT`/`UNIT`
symmetrically and recomputes `texels(size)` per axis), or rewriting the
blur/shadow raster pool (owned by
[Effects raster pool, physical thumbnail scaling, R8 shadows, and fast-path shading](/quest/m0/perf/effects-pool-and-shadows.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, narrowed in
`/quest-review`): ✅ clamp bilinear sample coordinates inward by half a
source texel inside `effect.wgsl::fetch` after the `within(uv, draw.valid)`
guard (rejected: copying every cropped source into an intermediate texture
before sampling, which adds per-layer GPU bandwidth and VRAM; tracking
active UV bounds across `div_ceil(2)` blur halvings, which is unnecessary
because `Effects::pass` maps full-to-full symmetrically).

Why this matters:

- In `rs/moq-scene/src/effect.wgsl:86-92`, `fetch(uv)` returns transparent
  outside `draw.valid`, then calls
  `textureSampleLevel(input, bilinear, uv, 0.0)` directly for any `uv` inside
  `draw.valid`.
- Every pixel within 0.5 source texels of a crop edge passes `within(...)`
  and hardware-interpolates with cropped-out texels outside `draw.valid` —
  producing a shimmering 1-texel seam along cropped window title bars, black
  letterbox bars, or adjacent monitors (widening into a colored edge glow
  under upscaling or blur).

Implementation steps:

1. **Half-texel crop clamp (`rs/moq-scene/src/effect.wgsl`)**:
   - In `fetch(uv)`, after `!within(uv, draw.valid.xy, draw.valid.zw)` returns
     `vec4<f32>(0.0)`, compute
     `let half = 0.5 / vec2<f32>(textureDimensions(input));` and clamp `uv`
     to `[min(draw.valid.xy + half, mid), max(draw.valid.zw - half, mid)]`
     (where `mid = (draw.valid.xy + draw.valid.zw) * 0.5` guards sub-texel
     crops).
2. **Tests**:
   - Add GPU pixel tests in `rs/moq-scene/src/effect.rs` rendering a texture
     whose left half is pure white and right half is pure black with
     `crop.left = 0.5` at 1x, 2x upscale, and with Gaussian blur, asserting
     every output pixel is pure black with zero white bleed along the
     cropped seam.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - also edits `effect.rs` and `effect.wgsl`
- [Effects raster pool, physical thumbnail scaling, R8 shadows, and fast-path shading](/quest/m0/perf/effects-pool-and-shadows.md) - also touches `effect.rs` and `effect.wgsl`
