# [S] Prune Studio to a lean m0

## Goal

Studio ships as a lean, maintainable standalone streaming studio with low-value
shipped features removed, overbuilt core systems simplified, and all unused
dependencies, fixtures, and documentation cleaned out, so `m0` ships faster
with far less code, compile time, and maintenance.

Non-goals: adding new features beyond a simple native text layer replacing
Blitz overlays, changing hosted services outside this repository, or rewriting
the core egui/wgpu compositor.

This README's own work, once every child has merged: run a final sweep of
`README.md`, `rs/moq-studio/src/shots.rs`, root and crate `Cargo.toml` files,
and `Cargo.lock` to remove any remaining dead references, stale mock-up notes,
or unused dependencies left behind by the removals, and verify `just ci` passes.
In particular, remove the verified post-prune leftovers from `#441`/`#443`/`#448`:

- ~100 lines of dead `since` / `program_since` timeline plumbing in
  `rs/moq-scene/src/compositor.rs` (`program_start`, `program_shown`,
  `program_since()`, `Switch.from_start`, `Output.start`, `Thumb.start`,
  `Nest.since`, `Nesting::drawn`) and the unused public `Ease` enum
  (`rs/moq-scene/src/lib.rs`, `collection.rs`).
- Dead "scene cannot go on program" machinery (`Collection::refuses` beyond
  existence checks, `ScenePad.refused`, `OffAir.refused`, unreachable fallback
  in `ui/inspector.rs`, and stale copy in `README.md`).
- Unreleased-version compatibility shims and migration prose (`stream.rs`'s
  `earlier` removal, `show.rs`'s `.history.toml`/`.markers.toml` skips, and
  multi-paragraph v1 removed-field migration guides in `README.md`, since
  Studio is unreleased per `REVIEW.md`).

## Plan

Cut the heaviest, least-used, and most entangled subsystems first in parallel
PRs so `compositor.rs`, `engine.rs`, `collection.rs`, `publish.rs`, and
`shots.rs` shrink quickly, then collapse per-source tracks and the `MODS` page
once their last consumers are gone.

Each child updates `README.md` and `rs/moq-studio/src/shots.rs` for the surface
it removes and marks breaking scene-file or flag removals with `!` in its PR
title per `CONTRIBUTING.md`.
