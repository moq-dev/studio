# [S] Delete the MODS page and move Guest rooms and Both formats into Settings

## Goal

The `MODS` title-bar page, its feature-flag system (`rs/moq-studio/src/mods.rs`,
`ui/mods.rs`), and its bundled WebP card images are completely removed. The two
remaining optional features (**Guest rooms** and **Both formats**) live directly
in Settings > Guests and Settings > Show without an extra feature-flag layer.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ delete the `MODS` page and
feature-flag system and move Guest rooms and Both formats into normal Settings
panes (rejected: keeping `MODS` for 2 to 3 remaining options). Once the other
niche features are deleted, `MODS` is unnecessary indirection.

- Delete `rs/moq-studio/src/mods.rs`, `rs/moq-studio/src/ui/mods.rs`,
  `rs/moq-studio/mods/` (`*.webp`), and the `mod-pictures` recipe from
  `justfile`. Drop `image`'s `webp` feature from `rs/moq-studio/Cargo.toml` if
  unused elsewhere.
- Remove `Page::Mods` from the title bar (leaving the unified Studio workspace
  with no top-level page tabs once MIX, REVIEW, and GRAPH are also gone).
- Expose **Guest rooms** directly in Settings > Guests (showing Add's **Guest**
  button whenever a room is configured, or always available to invite once set
  up) and **Both formats** directly in Settings > Show. Put
  [Audio is layers](/quest/m0/ux/audio-layers.md)'s Separate recording mix
  toggle directly in Settings > Recording instead of behind a mod (encoding a
  separate Opus recording track only when the recording mix differs from the
  stream mix, as
  [Simplify local recording](/quest/m0/prune/simplify-recording-and-source-tracks.md)
  specifies).
- Update `AGENTS.md` (remove the `MODS` page rule), `README.md`,
  `rs/moq-studio/src/shots.rs`, `quest/m1/dual-format-check.md`,
  `quest/m1/try-settings.md`, and tests.

## Required

- [Audio is layers](/quest/m0/ux/audio-layers.md) - removes Audio scenes and the MIX page
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes Published scenes mod
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes Replay and REVIEW mod
- [Delete Keep out of the way, Slots, Roles, and Auto-reflow](/quest/m0/prune/drop-smart-layout.md) - removes Smart layout mod
- [Delete Phone Remote](/quest/m0/prune/drop-phone-remote.md) - removes Phone remote mod
- [Delete Scene Graph, Studio Mode, and Multiview](/quest/m0/prune/drop-niche-ui-pages.md) - removes Scene graph, Studio mode, and Multiview mods
- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - removes Linked layers mod
