# [S] Prune pre-1.0 guest redirect shim, clean stale metadata, and decompose engine.rs

## Goal

Remove the remaining pre-1.0 compatibility redirect (`js/studio/src/routing.ts`
for root `join.studio.moq.dev/#...` links) by fixing `JOIN_PAGE` at the source,
clean stale WASM/target comments in config and crate READMEs, and split the
2,845-line `rs/moq-studio/src/engine.rs` monolith into cohesive submodules so
future mixer changes don't bolt onto one catch-all file.

Non-goals: changing runtime audio/video behavior or `LiveController` semantics
(owned by `audio-starvation-and-room-flake.md` and
`live-controller-and-export-fixes.md`), or splitting `rs/moq-scene` for
`wasm32` (deferred until post-`m0` client-side WebGPU stage rendering).

## Plan

Decided 2026-12-29 with the maintainer (`VISION.md` / `AGENTS.md` audit
`/quest-plan`):

- **Prune pre-1.0 shims & stale claims:** ✅ point `JOIN_PAGE` directly at
  `/join/` and delete `js/studio/src/routing.ts`, remove unverified `wasm`
  claims from `rs/moq-scene` / `clippy.toml` and stale `wgpu` comment from
  `Cargo.toml`, and split `engine.rs` along clean internal subsystem boundaries
  (guest invite tokens expire after 4h by default, so no long-lived root invite
  links exist).

Implementation steps:

1. **Fix `JOIN_PAGE` default and delete `routing.ts` shim (`rs/moq-studio/src/guests.rs`, `main.rs`, `test.rs`, `js/studio/`, `README.md`, `doc/guests.md`)**:
   - Update `JOIN_PAGE` in `rs/moq-studio/src/guests.rs:39` (and `--help` text
     in `rs/moq-studio/src/main.rs:227`, `rs/moq-studio/src/test.rs:120`,
     `README.md:98`, and `doc/guests.md:50`) from `https://join.studio.moq.dev/`
     to `https://join.studio.moq.dev/join/`.
   - Delete `js/studio/src/routing.ts`, `js/studio/src/routing.test.ts`, the
     `guestRedirect` branch in `js/studio/src/index.ts`, and its bullet in
     `js/studio/README.md:23`.
2. **Delete stale comments and unverified WASM prose (`Cargo.toml`, `clippy.toml`, `rs/moq-scene/README.md`)**:
   - Update `Cargo.toml:60-61` comment (drop the false "each crate's target tables
     add the native one" note; `moq-video` enables native `wgpu` backends).
   - Remove the stale `wasm32 lint` line from `clippy.toml:8` (keeping
     `allow-invalid = true` only if needed or explaining why).
   - Remove `"and future wasm targets"` from `rs/moq-scene/README.md:5` so it
     matches `AGENTS.md` (native-only until client-side WebGPU stage rendering
     introduces a `wasm32`-checked core).
3. **Decompose `rs/moq-studio/src/engine.rs` cleanly (`rs/moq-studio/src/engine/`)**:
   - Keep `rs/moq-studio/src/engine.rs` focused on the public `Engine`, `Gpu`,
     `Launch`, `Command`, and snapshot types (`engine.rs:1-6`).
   - Extract cohesive internal modules alongside existing `canvas.rs`,
     `edit.rs`, `export.rs`, `guests.rs`, `live.rs`, `outputs.rs`, and
     `thumbnails.rs` — specifically separating the program actor loop, GPU
     render/readback cache, audio bus/encoder lifecycle, and unit tests into
     dedicated submodules (`engine/program.rs`, `engine/render.rs`,
     `engine/readback.rs`, `engine/audio.rs`, `engine/test.rs` or equivalent
     clean split) with zero behavioral changes.

Validation: `just ci` and `just render-sw` pass, `bun run --cwd js/studio build`
succeeds cleanly, and `git grep guestRedirect` returns no matches.

## Related

- [audio-starvation-and-room-flake](/quest/m0/audio-starvation-and-room-flake.md) - decouples `source_tasks` and audio clock inside `engine.rs`
- [live-controller-and-export-fixes](/quest/m0/live-controller-and-export-fixes.md) - updates `ReadCache` and `LiveController` handling inside `engine.rs`
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - updates preview publishing inside `engine.rs`
- [docs-and-license-notice-accuracy](/quest/m0/docs-and-license-notice-accuracy.md) - cleans other pre-1.0 migration prose in `README.md` and `doc/`
