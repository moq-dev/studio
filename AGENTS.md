MoQ Studio is a headless GPU live mixer built on `moq-dev/moq` (`moq/`). See
`VISION.md` for product direction and anti-goals.

# Boundaries

- `rs/moq-studio`: single-show headless mixer, audio/video orchestration,
  guests, recording, and HTTP/WS control API.
- `rs/moq-scene`: UI-free, display-free scene graph, live sources, and `wgpu`
  compositor.
- `rs/moq-egress`: codec-free remuxing fan-out to RTMP, RTMPS, and WHIP.
- `js/studio`: producer and guest web UI strictly over the mixer's public
  `/api/v1` and `/api/v1/moq` endpoints and the room relay for guest/host
  sessions (no privileged side-channels).
- `moq/`: media, capture, codecs, audio, catalog, and transport land in
  `moq-dev/moq` first (with a moq-side test), then bump via `just upgrade-moq`.
  Never edit `moq/` here or point it off `moq`'s `main`.

# Rules

- Studio is pre-1.0: zero compatibility shims, legacy redirects, or migration
  prose. Delete dead code and flags immediately, and rewrite weak abstractions
  cleanly instead of patching around them.
- Optimize and measure by frame time (including GPU completion), GPU copies,
  `queue.submit()` count, and encoder load.
- Run `just ci` before pushing (includes `render-sw` on Linux when Rust or
  render inputs change). Keep `rs/moq-studio/src/api.rs`,
  `js/studio/src/api.ts`, `js/studio/src/producer/state.ts`, `README.md`, and
  `doc/` semantically in lockstep for API, flag, UI, scene-file, or output
  changes.

Install [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on the
host so `quest` is on `PATH` before entering the dev shell.
Quests: before any work, run `quest context` and follow it, unless this session
already holds its rules.
Change skills upstream in kixel-ai/quest and bump the flake input.
