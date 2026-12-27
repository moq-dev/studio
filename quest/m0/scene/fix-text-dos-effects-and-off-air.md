# [S] Fix moq-scene text DoS, effects pool pinning/NaN uniforms, and fail-loud set_off_air

## Goal

Eliminate the P0 zero-advance-glyph `Source::Text` DoS, fix `Effects::region`
`NaN` GPU uniforms on extreme blur/shadow radii and `Draw::prepared`
cross-target raster pool pinning, make `Compositor::set_off_air` fail loud on
absent `SceneId`s, and tighten `media::container` `ftyp` sniffing, keeping
`moq-scene` strictly UI-free.

Non-goals: adding system/fallback font shaping or CJK/emoji support to
`Source::Text`, or moving seekable MP4 import into `moq-mux` (tracked upstream
in [moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602)).

## Plan

Salvaged from open PR `#565` (the verified `moq-scene` fixes that remain
directly relevant in the pure headless compositor). If `#565` merges first,
this quest is completed by it.

Implementation steps:

1. **Fix `Source::Text` P0 DoS & CPU waste (`rs/moq-scene/src/text.rs`)**:
   - After NFC normalization, reject control characters (including `'\0'`,
     allowing only `\n`/`\r`/whitespace normalized to `' '`) while preserving
     combining marks in `U+0300..U+036F`.
   - Enforce an explicit maximum glyph count and bail early in `Text::layout`
     once width or height exceeds `MAX_SIDE` (4096).
   - Cache rasterized `(char -> (Metrics, Vec<u8>))` per `Text::draw()` call
     and skip per-pixel corner rounding when `background.is_none() && radius == 0`.
2. **Fix `Effects::region` `NaN` uniforms & cross-target raster pool pinning (`rs/moq-scene/src/effect.rs`, `rs/moq-scene/src/compositor.rs`)**:
   - Clamp or reject extreme blur/shadow radii in `Filter::validate` /
     `Effects::region` before `3.0 * sigma` or `Area::width()` overflows to
     `f32::INFINITY` and produces `NaN` vertex clip rects.
   - Retain cached `Prepared` entries across targets only for items drawn on
     multiple targets (`LayerId::Top` or shared nested/program scenes),
     releasing single-target item leases between targets so `Effects::acquire`
     reuses rasters.
   - Skip `DropShadow` stages when `color.0[3] == 0`.
3. **Make `Compositor::set_off_air` fail loud (`rs/moq-scene/src/compositor.rs`)**:
   - Change `Compositor::set_off_air` to take `&Collection` and return
     `Result<(), Error>`, rejecting an absent `SceneId` consistently with
     `cut` and `transition`.
4. **Tighten `media::container` `ftyp` sniffing (`rs/moq-scene/src/media.rs`)**:
   - Reject image-only `ftyp` brands (`avif`, `avis`, `heic`, `heix`, `mif1`,
     `msf1`) so HEIC/AVIF images are not misclassified as `ContainerFormat::Mp4`.
5. **Verify**:
   - Regression tests for control-char refusal, bounded rejection of huge
     combining-mark or 1M-char `Text` inputs, finite `Effects::region`
     uniforms on `f32::MAX` radii, cross-target raster pool reuse,
     absent-`SceneId` rejection in `set_off_air`, and AVIF/HEIC `ftyp`
     rejection.
   - `just ci` and `just render-sw` pass.
