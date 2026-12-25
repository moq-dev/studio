# [L] Effects raster pool, physical thumbnail scaling, R8 shadows, and fast-path shading

## Goal

`rs/moq-scene/src/effect.rs` and `effect.wgsl` size intermediate rasters from
physical target texels instead of logical canvas dimensions, recycle transient
rasters within a single frame using a bucketed ping-pong pool, render drop
shadows as single-channel `R8Unorm` blurs (drawn directly onto the target when
terminal, or composited into a transient raster when filters/opacity follow),
precompute bilinear-offset Gaussian weights on the CPU, and fold clamp-safe
linear color filters with a minimal `fs_blit` fast path — keeping `moq-scene`
strictly UI-free and visually faithful to existing Gaussian blur output.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ exact separable
Gaussian with CPU-precomputed bilinear-offset taps + `R8Unorm` direct-to-canvas
shadows + physical-target thumbnail scaling + bucketed intra-frame ping-pong
pool + folded color matrix & `fs_blit` (rejected: Dual-Kawase blur, which
diverges visually from CSS Gaussian golden shots).

Today:
- Off-air `256x144` scene-pad thumbnails pass `frame.canvas = 1920x1080` (or
  `3840x2160`) into `Effects::texels` (`effect.rs:1221`), allocating 56x–225x
  oversized `Rgba16Float` blur/shadow rasters.
- `Stage::Shadow` (`effect.rs:963-975`) calls `self.raster()` into
  `Rgba16Float` #1, then calls `self.blur(&picture, &Segment::default(), ...)`
  which calls `self.raster()` a second time (`effect.rs:1109`), blurs all 4
  `f16` channels when `fs_shadow` (`effect.wgsl:383`) reads only `.a`, and
  allocates a final compositing raster + fresh `extra` `BindGroup`.
- `Effects::acquire` (`effect.rs:1234`) retains every raster in `self.used`
  until the next frame (zero intra-frame reuse) and matches `self.free` by
  exact `(w, h)` (full allocation churn during resize/animation).
- `Uniform` is 1,024 bytes copied into a fresh `Vec<u8>` every frame
  (`effect.rs:799`), plain quads run `straight()`/loop/premultiply, and
  `fs_blur` (`effect.wgsl:372`) evaluates `exp()` up to 25 times per fragment.

Implementation:
- **Physical-target raster scaling**: Pass physical target dimensions (or
  `(tex_w / canvas_w, tex_h / canvas_h)`) into `Frame` / `Effects::texels` so
  thumbnail and downscaled passes never allocate rasters larger than the
  target's physical texels.
- **Bucketed intra-frame ping-pong pool**: Round transient raster extents to
  size buckets (e.g., power-of-2 / 256px steps, drawing into a clamped
  viewport + UV sub-rect) and release intermediate rasters back to the free
  list as soon as their consuming pass finishes within the same frame.
- **Single-channel `R8Unorm` shadows with terminal direct-draw fast path**:
  Extract alpha into `R8Unorm` directly (eliminating the redundant second
  `self.raster()` call) and run the separable blur in `R8Unorm` (8x less
  memory/bandwidth than `Rgba16Float`). When `Stage::Shadow` is the final
  stage with no subsequent filters or opacity (the common steady-state case),
  draw the colored shadow quad followed by the item picture directly onto the
  destination target — eliminating the final `fs_shadow` compositing raster
  and per-draw `extra` `BindGroup`. When any filter or opacity follows the
  shadow (such as a fade appending `Filter::Opacity` last), keep compositing
  picture+shadow into a transient raster first so downstream opacity/filters
  apply to them together without shadow bleed-through.
- **Precomputed bilinear-offset Gaussian blur**: Compute paired bilinear tap
  offsets and weights on the CPU per blur pass (zero `exp()` calls in
  `fs_blur`, ~2x fewer texture fetches, mathematically equivalent Gaussian
  output).
- **Clamp-safe color folding, `fs_blit`, and persistent uniform buffer**:
  Because `apply()` in `effect.wgsl:190` clamps channels to `[0, 1]` after
  each op, fold consecutive linear color ops on the CPU only when no
  intermediate result can leave `[0, 1]` (e.g., `Opacity`, `Grayscale`,
  `Sepia`, `Invert`; never across potentially out-of-range ops like
  `Brightness`, `Contrast`, `Saturate`, `HueRotate`); add a minimal `fs_blit`
  pipeline for unfiltered quads; reuse a persistent CPU staging buffer instead
  of allocating a new `Vec<u8>` per frame in `Effects::submit`.
- **Verification**: Existing `effect` / `compositor` visual tests and golden
  shots remain green (confirming exact Gaussian equivalence and faded-shadow
  parity), plus unit tests asserting thumbnail rasters stay bounded by
  physical thumbnail texels, intra-frame raster reuse bounds peak pool size
  across 10+ blurred/shadowed layers, and `R8Unorm` is used for shadows.

## Required

- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - removes LUTs, masks, blend modes, and `luma_key` from `effect.rs` and `effect.wgsl` first so we do not rewrite deleted shader paths
