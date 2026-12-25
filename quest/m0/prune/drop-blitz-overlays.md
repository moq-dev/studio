# [M] Replace Blitz/Vello HTML overlays with a simple native text layer

## Goal

The Blitz/Stylo/Vello HTML/CSS overlay engine (`rs/moq-scene/src/overlay.rs`)
and its 22 crates are removed from `moq-scene`. Adding **Text** from Quick Start
or Add creates a simple native text source rendered directly without a second
HTML engine; arbitrary HTML/CSS/JS graphics use CEF browser sources.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ delete Blitz/Vello overlays
and keep CEF browser sources plus a simple native text layer (rejected:
deleting both Blitz and CEF; keeping Blitz overlays; keeping Private Panels).
Shipping two web engines carries 22 crates (including beta `blitz-*` pinned to
`wgpu`, `stylo`, and `vello`) for a subset that has no JS, SVG, `filter`, or
`text-shadow`.

- Delete `rs/moq-scene/src/overlay.rs` and remove `anyrender_vello`,
  `blitz-dom`, `blitz-html`, `blitz-paint`, `blitz-traits`, `base64`,
  `cssparser`, `notosans`, `parley`, `percent-encoding`, `style` (`stylo`),
  `vello`, and `wuff` from `rs/moq-scene/Cargo.toml`. Also remove `"rc"` from
  `serde`'s workspace features in root `Cargo.toml` (only used by
  `Source::Overlay`'s `Arc<str>`) and update the stale `stylo` comment on
  `python3` in `flake.nix:205-207` (keep `python3` in `devShells.default`, as
  `packaging/macos/dmg.sh:16` still uses `python3 -m venv`).
- Replace `Source::Overlay` with a simple `Source::Text` (plain text string,
  font size, text color, optional background fill/padding/radius) rasterized
  with a single lightweight rasterizer (`fontdue`, or `skrifa` already in
  `Cargo.lock` via `epaint`) and one bundled font to an RGBA texture on edit,
  uploaded once to wgpu.
- Note on packaging parity: the Linux Flatpak currently builds without `cef`
  (`packaging/flatpak/live.kixel.studio.yml:41`) and Windows browser sources
  wait on [Browser sources on Windows](/quest/m0/browser-source/windows.md);
  until CEF ships on those packages, they offer plain native text rather than
  arbitrary HTML graphics. Studio is unreleased, and keeping 22 Blitz/Stylo/Vello
  crates solely as a temporary fallback is not worth the cost.
- Wire Quick Start's **Web / Text** and Add's **Text** button plus the layer
  inspector to edit the native text fields directly.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and scene-file examples
  (mark breaking `overlay` removal with `!` in the PR title).
