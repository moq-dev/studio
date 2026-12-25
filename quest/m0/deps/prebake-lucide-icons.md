# [M] Pre-bake Lucide icons in build.rs and delete egui_extras

## Goal

`moq-studio` renders all 67 bundled Lucide UI icons from a build-time
rasterized sprite atlas instead of parsing SVGs at runtime, removing
`egui_extras` (`svg` feature) and its 15 unique runtime crates (plus 11
duplicate crate pairs) from every build.

## Plan

Decided 2026-12-25 (maintainer, /quest-plan): ✅ pre-bake the 67 static
monochrome Lucide SVGs in `build.rs` and delete `egui_extras` from runtime
(rejected: keeping `egui_extras` and only downgrading `[build-dependencies]`
`resvg` 0.50 -> 0.45; dropping). `egui_extras` (`svg`) serves only 67 static
compile-time white SVGs (`rs/moq-studio/assets/icons/*.svg`), yet pulls 15
unique runtime crates (`resvg 0.45`, `usvg 0.45`, `tiny-skia 0.11`,
`tiny-skia-path 0.11`, `roxmltree 0.20`, `svgtypes 0.15`, `imagesize 0.13`,
`kurbo 0.11`, `png 0.17`, `base64 0.22`, `bitflags 1.3`, `enum-map`,
`enum-map-derive`, `simplecss`, `egui_extras`) and duplicates 11 crate pairs
against the rest of the workspace.

- Extend `rs/moq-studio/build.rs` (which already uses `resvg 0.50` to rasterize
  `packaging/live.kixel.studio.svg`) to rasterize every SVG in
  `rs/moq-studio/assets/icons/*.svg` into a packed multi-size atlas covering
  the UI's 10–36 pt icon sizes across 1×/1.5×/2×/3× DPI without aliasing or
  upscaling (since `egui-wgpu` uploads single-mip textures, bake discrete
  physical pixel tiers such as 12, 16, 24, 32, 48, 64, and 112 px cells with
  1 px padding so thin Lucide strokes are never bilinearly downscaled >2× onto
  10–18 px on 1× displays and 36 pt icons stay sharp through 3× DPI), emitting `cargo::rerun-if-changed` for the icon directory/files
  and a generated table mapping each `(Icon, tier)` to its UV rect in
  `OUT_DIR`.
- Remove `egui_extras::install_image_loaders(ctx)` from
  `rs/moq-studio/src/kit.rs:99` and `egui_extras` from
  `rs/moq-studio/Cargo.toml:60`.
- Update `rs/moq-studio/src/kit/icon.rs` to upload the pre-baked atlas once per
  `egui::Context` via `ctx.load_texture` (`TextureOptions::LINEAR`, white RGB +
  rasterized alpha so `egui::Image::tint` colors each icon identically to
  today), update `Icon::image` to take `ctx: &egui::Context` (or `ui: &egui::Ui`)
  so it can look up the cached atlas texture and `pixels_per_point()`, and
  select the smallest tier `>= (size * pixels_per_point).ceil()` (clamped to
  the largest tier) when drawing each `Icon` from its atlas UV rect.
- Keep `resvg 0.50` strictly in `[build-dependencies]` (zero runtime `resvg`
  copy).
- Verify `cargo tree --locked -p moq-studio -e normal -i resvg` prints nothing,
  `just ci` passes, `just shots` renders icons crisply at 1× and 2× DPI, and
  dispatch `flatpak.yml` and `macos.yml` per `CONTRIBUTING.md` (since
  `rs/moq-studio/build.rs` changes).
