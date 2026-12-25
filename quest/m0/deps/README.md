# Trim Studio dependencies and duplicate crates

## Goal

Shrink `moq-dev/studio`'s compile graph, duplicate crate versions, release
binary size, and JS/Nix install footprint by deleting or feature-trimming
unused, redundant, and over-featured existing dependencies across
`moq-studio`, `moq-scene`, `moq-studio-camera`, `js/join`, and `flake.nix`.

Non-goals: replacing `eframe`/`egui`/`winit` or `cef`, adding new dependencies
to replace hand-rolled code, dropping `eframe`'s `default_fonts` fallback,
re-opening `wgpu-unpatch` (blocked on `emilk/egui#9018` and
`moq-dev/moq#10830`), or overriding `quest`'s intentional `nixpkgs-bun` pin.

## Plan

Split into independent parallel cuts so each PR stays small and verifiable
without waiting on the rest; `replace-global-hotkey.md` requires
`dev-quality/ci-feature-and-windows-checks.md` so Windows CI runs tests, and
`trim-wgpu-backends.md` requires `pin-moq.md` (carrying landed
[moq-dev/moq#14066](https://github.com/moq-dev/moq/pull/14066)) plus the
prerequisite removals that currently force `wgpu`'s default features on.

Upstream bloat inherited from `moq-dev/moq` and `kixelated/mp4-atom` is tracked
upstream via:

- [moq-dev/moq#14048](https://github.com/moq-dev/moq/issues/14048) (`wgpu` `default-features = false` — landed via [moq-dev/moq#14066](https://github.com/moq-dev/moq/pull/14066), carried by [Pin current moq](/quest/m0/pin-moq.md))
- [moq-dev/moq#14049](https://github.com/moq-dev/moq/issues/14049) (macOS `objc2-*` `default-features = false`)
- [moq-dev/moq#14050](https://github.com/moq-dev/moq/issues/14050) (`moq-tokio` feature-gating `mdns-sd`, `reqwest`, and `tokio` `"full"`)
- [moq-dev/moq#14051](https://github.com/moq-dev/moq/issues/14051) (split `typedoc`, `publint`, and `@babel/parser` out of `@moq/common` runtime deps)
- [kixelated/mp4-atom#286](https://github.com/kixelated/mp4-atom/issues/286) (`thiserror` 1 -> 2)
