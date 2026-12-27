MoQ Studio is moving to a headless GPU mixer (`rs/moq-studio`) and a web studio for producers and guests (`js/studio`).

# Required

- Keep show state and mixing in `moq-studio`, GPU compositing in `rs/moq-scene`, and RTMP, RTMPS and WHIP output in `rs/moq-egress`. The web studio controls the mixer through its API.
- Keep `moq-scene` UI-free so headless compositors and wasm can reuse it.
- Measure performance by frame time, GPU copies, and encoder load.
- Keep system libraries out of default builds. `just ci` exercises the optional mixer codecs. `just render-sw` tests the compositor and encoder probe on software Vulkan.

# Upstream (`moq/`)

- Media, capture, codecs, audio, catalog, and transport work lands in `moq-dev/moq` first (with a moq-side test), then bumps the `moq` gitlink via `just upgrade-moq`. Never edit `moq/` here or point the submodule off moq's `main` (`sh/check-moq-main.sh`).
- Every moq crate is a path dep into `moq/` in root `Cargo.toml` (`sh/check-moq-pin.sh`). Follow `moq/rs/AGENTS.md` (especially `kio::clock`, banned direct clock reads in `clippy.toml`, and never branching on negotiated protocol version).

# Development

PRs target `main`. Run `just ci` before pushing. Update `README.md` in the same PR when changing user-facing flags, APIs, web controls, scene files, or outputs.

Install [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on the host so `quest` is on `PATH` before entering the dev shell.
Quests: before any work, run `quest context` and follow it, unless this session already holds its rules.
Change skills upstream in kixel-ai/quest and bump the flake input.
