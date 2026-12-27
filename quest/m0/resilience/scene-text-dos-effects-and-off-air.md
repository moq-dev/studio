# [S] Fix moq-scene text DoS, effects pool pinning/NaN uniforms, and fail-loud set_off_air

## Goal

Eliminate the P0 zero-advance-glyph `Source::Text` DoS executed under
`engine.state.lock()` (`#448`), fix `#539`'s `Effects::region` `NaN` GPU
uniforms on valid extreme radii and `Draw::prepared` cross-target raster pool
pinning, make `Compositor::set_off_air` fail loud on absent `SceneId`s
(`#543`), and tighten `media::container` `ftyp` sniffing (`#501`), keeping
`moq-scene` strictly UI-free.

Non-goals: adding system/fallback font shaping or CJK/emoji support to
`Source::Text` (bundled Noto Sans stays Latin/Greek/Cyrillic; complex scripts
use browser sources), removing `Source::Text`'s per-keystroke thread (already removed in `#551`), or moving
seekable MP4 import into `moq-mux` (tracked upstream in
[moq-dev/moq#14602](https://github.com/moq-dev/moq/issues/14602)).

## Plan

Decided 2026-12-27 (maintainer delegated all decisions during `/quest-plan`,
explicitly authorizing breaking API changes):
✅ keep bundled `NotoSans-SemiBold.ttf` with zero new shaping dependencies and
fix the P0 DoS directly in `text.rs` (rejected: adding `cosmic-text`/`parley`
system fallback shaping);
✅ change `Compositor::set_off_air` to take `&Collection` and return
`Result<(), Error>` so absent `SceneId`s fail loud consistently with `cut` and
`transition` (rejected: keeping the infallible signature and relying solely on
callers + `retain`); and
✅ fix `#539`'s `Draw::prepared` pool pinning in `m0` rather than waiting on
`m1` (`#553`).

Implementation steps:

1. **Fix `Source::Text` P0 DoS & CPU waste (`rs/moq-scene/src/text.rs`)**:
   - After NFC normalization, reject control characters (including `'\0'`,
     allowing only `\n`/`\r`/whitespace already normalized to `' '`). Keep
     combining marks in `U+0300..U+036F` (which `sh/kit-assets.sh:37`
     deliberately includes for letters without precomposed NFC forms, such as
     stressed Cyrillic vowels) and rely on the explicit glyph cap below to
     bound zero-advance runs.
   - Enforce an explicit maximum glyph count and bail early in `Text::layout`
     as soon as `right - left` or `lines * new_line_size` exceeds `MAX_SIDE`
     (4096) instead of laying out arbitrarily large strings first.
   - Cache rasterized `(char -> (Metrics, Vec<u8>))` per `Text::draw()` call
     and skip the per-pixel `inside()`/`hypot()` loop when `background.is_none()
     && radius == 0`.
2. **Fix `#539` `Effects::region` `NaN` uniforms & cross-target raster pool pinning (`rs/moq-scene/src/effect.rs`, `rs/moq-scene/src/compositor.rs`)**:
   - Clamp or reject extreme blur/shadow radii in `Filter::validate` /
     `Effects::region` before `3.0 * sigma` or `Area::width()` overflows to
     `f32::INFINITY` and produces `+inf * 0.0 = NaN` vertex clip rects; update
     `effect/test.rs`'s `f32::MAX` test to assert finite `Region.area` and
     uniform `rect`/`texels`.
   - Fix `Draw::item` (`compositor.rs`) pinning non-shared items' `Prepared`
     (and `Lease`s) in `draw.prepared` for the entire `Pass::draw`: retain
     cached `Prepared` entries across targets only for items that can actually
     be drawn on multiple targets (`LayerId::Top` or shared nested/program
     scenes), releasing single-target item leases between targets so
     `Effects::acquire` (`strong_count == 1`) reuses rasters across program,
     off-air, nested, and output passes.
   - Skip `DropShadow` stages when `color.0[3] == 0`.
3. **Make `Compositor::set_off_air` fail loud & clear stale preview state (`rs/moq-scene/src/compositor.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Change `Compositor::set_off_air` to take `&Collection` and return
     `Result<(), Error>` (rejecting an absent `SceneId`, matching `cut` and
     `transition`), eliminating phantom off-air GPU passes on dangling IDs.
   - Document `off_air` clearing on `cut`/`transition` and `set_off_air(Some(program))`,
     and remove the redundant `set_off_air` call in `compositor/tests/crop.rs:16`.
4. **Tighten `media::container` `ftyp` sniffing (`rs/moq-scene/src/media.rs`)**:
   - Reject image-only `ftyp` brands (`avif`, `avis`, `heic`, `heix`, `mif1`,
     `msf1`) so dropped HEIC/AVIF images fail with an unsupported-image error
     rather than being misclassified as `ContainerFormat::Mp4`.
5. **Validation**:
   - Add regression tests for NUL / control-char refusal, bounded rejection of
     huge combining-mark or 1M-char `Text` inputs while still accepting valid
     combining-mark text (e.g. stressed Cyrillic `а` + `\u{0301}`), finite
     `Effects::region` & uniform rects on `f32::MAX` blur and shadow radii,
     cross-target raster pool peak reuse in `Compositor`, absent-`SceneId`
     rejection in `set_off_air`, and AVIF/HEIC `ftyp` rejection.
   - `just ci` and `just render-sw` pass.

## Related

- [Lazy source pull and dirty cache](/quest/m1/perf/lazy-source-pull-and-dirty-cache.md) - `m1` compositor frame & prepared-draw caching
