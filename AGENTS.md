MoQ Studio is a headless GPU live mixer (`rs/moq-studio`), UI-free `wgpu` scene
compositor (`rs/moq-scene`), remuxing egress fan-out (`rs/moq-egress`), and web
producer/guest studio (`js/studio`) built on `moq-dev/moq` (`moq/`). See
`VISION.md` for product direction and anti-goals.

# Architecture & Speed

- Keep show state and mixing in `moq-studio`, UI-free/display-free compositing
  in `rs/moq-scene` (native-only for now; split a `wasm32`-checked core only
  when building client-side WebGPU stage rendering), codec-free remuxing
  fan-out in `rs/moq-egress`, and all producer/guest UI in `js/studio` strictly
  over the mixer's public API and MoQ endpoints (no privileged side-channels).
- Pre-1.0 means zero compatibility shims, legacy redirects, or migration prose.
  Delete dead code and flags immediately; when an abstraction fights a clean
  solution (such as monolithic actor/thread coupling), rewrite it cleanly
  instead of patching around it.
- Keep link-time system libraries out of default builds (runtime dlopen for
  Vulkan/NVENC/libva is fine). Optimize and measure by frame time, GPU copies,
  `queue.submit()` count, and encoder load.

# Upstream (`moq/`)

- Media, capture, codecs, audio, catalog, and transport work lands in
  `moq-dev/moq` first (with a moq-side test), then bumps `moq/` via
  `just upgrade-moq`. Never edit `moq/` here or point it off `moq`'s `main`.
- Follow `moq/rs/AGENTS.md`, especially `kio::clock` (use `kio::clock::Manual`
  for deterministic time tests; never add `#[cfg(test)]` timer clamps or sleeps
  in production code).

# Proof & Gates

- Prove invariants mechanically: model non-trivial state machines exhaustively
  with `klaw`, cover scene, edit, geometry, and wire invariants with property
  tests (`proptest` / `fast-check`) or fuzzers, and replace prose rules with
  mechanical checks wherever possible.
- Keep the Rust control API (`rs/moq-studio/src/api.rs`), TypeScript client
  (`js/studio/src/api.ts`, `js/studio/src/producer/state.ts`), and `doc/api.md`
  in lockstep with contract coverage against the real server, not only `Fake`.
- PRs target `main`. Run `just ci` before pushing, and run `just render-sw`
  whenever touching `rs/moq-scene`, `rs/moq-studio`, `rs/moq-egress`, or `moq/`.
  Update `README.md` and `doc/` in the same PR for any user-visible flag, API,
  UI, scene-file, or output change.

Install [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on the
host so `quest` is on `PATH` before entering the dev shell.
Quests: before any work, run `quest context` and follow it, unless this session
already holds its rules.
Change skills upstream in kixel-ai/quest and bump the flake input.
