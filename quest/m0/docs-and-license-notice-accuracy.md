# [S] Prune pre-1.0 guest redirect shim, fix doc drift, and update license notice

## Goal

Remove the remaining pre-1.0 compatibility redirect (`js/studio/src/routing.ts`
for root `join.studio.moq.dev/#...` links) by fixing `JOIN_PAGE` at the source,
clean stale WASM/target comments in config and crate READMEs, fix factual drift
and strip pre-1.0 migration prose across `README.md`, `doc/`,
`rs/moq-scene/README.md`, and `rust-toolchain.toml`, and resolve the stale
`jpeg-encoder` license exception comment in `deny.toml`.

Non-goals: decomposing `rs/moq-studio/src/engine.rs` (moved to
[split-engine-monolith](/quest/m1/split-engine-monolith.md) so it does not
collide with active `m0` engine fixes), pruning harmless internal Rust helpers,
or changing mixer runtime behavior.

## Plan

Decisions settled 2026-12-29 and 2026-12-30 with the maintainer (`/quest-plan`):

- **Focus on factual accuracy, pre-1.0 shim pruning, and compliance:** ✅
  combine the `JOIN_PAGE`/`routing.ts` shim deletion and stale config/WASM
  comments with verified documentation fixes, pre-1.0 migration-prose removal,
  and the stale `deny.toml` `jpeg-encoder` notice into one `[S]` cleanup quest
  (rejected: keeping two overlapping docs/shim quests in `m0`; bundling
  gratuitous deletions of harmless internal helpers like `AudioCodec::ALL`,
  `PRESETS`, or `Room::leave`).

Implementation steps:

1. **Fix `JOIN_PAGE` default and delete `routing.ts` shim (`rs/moq-studio/src/guests.rs`, `main.rs`, `test.rs`, `js/studio/`, `README.md`, `doc/guests.md`)**:
   - Update `JOIN_PAGE` in `rs/moq-studio/src/guests.rs:39` (and `--help` text
     in `rs/moq-studio/src/main.rs:227`, `rs/moq-studio/src/test.rs:120`,
     `README.md:98`, and `doc/guests.md:50`) from `https://join.studio.moq.dev/`
     to `https://join.studio.moq.dev/join/` (guest tokens expire after 4h by
     default, so no long-lived root invite links exist).
   - Delete `js/studio/src/routing.ts`, `js/studio/src/routing.test.ts`, the
     `guestRedirect` branch in `js/studio/src/index.ts`, and its bullet in
     `js/studio/README.md:23`.
2. **Delete stale comments, pre-1.0 migration prose, and doc drift (`Cargo.toml`, `clippy.toml`, `README.md`, `doc/`, `rs/moq-scene/README.md`, `rust-toolchain.toml`, `js/studio/src/producer/inspector.ts`)**:
   - Update `Cargo.toml:60-61` comment (drop the false "each crate's target
     tables add the native one" note; `moq-video` enables native `wgpu`
     backends), remove the stale `wasm32 lint` line from `clippy.toml:8`
     (keeping `allow-invalid = true` only if needed or explaining why), and
     remove `"and future wasm targets"` from `rs/moq-scene/README.md:5` so it
     matches `AGENTS.md`.
   - Delete pre-1.0 upgrade/changelog notes from `README.md:18-21` ("Remove
     calls to `set_layout_revision`", consolidating Rust embedding notes into
     one section), `README.md:82-85` (`[video.NAME]` migration guide),
     `README.md:143` ("Query tokens are no longer accepted."), and
     `doc/producer.md:26-27` ("Old `?token=` links no longer sign in.").
   - Update `doc/deployment.md:105` to match `README.md` / `CONTRIBUTING.md`
     for path-scoped `just ci` and `just ci --all`.
   - Update `doc/producer.md:88` (and `js/studio/src/producer/inspector.ts:391`)
     to document `Ctrl+Enter` / `Command+Enter` matching
     `js/studio/src/producer/fields.ts:123-124`.
   - Fix `doc/guests.md:49-58` to state that non-loopback `http://`
     `--join-page` URLs are rejected at startup (`rs/moq-studio/src/guests.rs:345`)
     and list `*` among forbidden guest name characters
     (`rs/moq-studio/src/guests.rs:607`).
   - Fix `rs/moq-scene/README.md:26` link text/target mismatch
     (`doc/scene-file.md`) and remove the stale `nix/overlay.nix` reference in
     `rust-toolchain.toml:6`.
3. **Fix stale `jpeg-encoder` license note and IJG notice (`deny.toml`)**:
   - Update `deny.toml:34-37`, which still claims Studio does not use
     `jpeg-encoder`, whereas `rs/moq-studio/Cargo.toml:35` directly depends on
     `jpeg-encoder = "0.7.1"` for `/preview/frame` and thumbnails (`engine.rs`).
     Ensure the required IJG attribution notice is documented/shipped per `#499`.

Validation: `just ci` passes (including `moq-scene --test docs`, `cargo deny`,
`bun run --cwd js/studio build`, and `quest check`), `git grep guestRedirect`
returns no matches, and every relative Markdown link and anchor resolves.
