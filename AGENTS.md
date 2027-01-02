MoQ Studio is a headless GPU live mixer built on `moq-dev/moq` (`moq/`). See `VISION.md` for product direction and anti-goals.

# Boundaries

- `rs/moq-studio`: single-show headless mixer, A/V orchestration, guests, recording, and HTTP/WS control API.
- `rs/moq-scene`: UI-free, display-free scene graph, live sources, and `wgpu` compositor.
- `rs/moq-egress`: codec-free remuxing fan-out to RTMP, RTMPS, and WHIP.
- `js/studio`: producer and guest web UI strictly over `/api/v1`, `/api/v1/moq`, and the room relay (no privileged side-channels).
- `moq/`: land media, capture, codecs, audio, catalog, and transport changes in `moq-dev/moq` first (with a moq-side test), then bump via `just upgrade-moq`. Never edit `moq/` here or point it off `moq`'s `main`.

# Rules

- Studio is pre-1.0: zero compat shims, legacy redirects, or migration prose.
- Optimize and measure by frame time (including GPU completion on warm, changing frames, never CPU submit alone), GPU copies, `queue.submit()` count, and encoder load.
- **Rust (`rs/`):** Use `Gpu::noop()` for non-pixel tests; thread `kio::clock::Manual` into spawned OS threads as well as async tasks. Media/GPU tests must assert real non-blank video and expected audio (never silently skipping `Read::Gap`/`Read::End`) with a negative control that fails.
- Run `just ci` before pushing (includes `render-sw` on Linux when Rust or render inputs change). Keep `rs/moq-studio/src/api.rs`, `js/studio/src/api.ts`, `js/studio/src/producer/state.ts`, `README.md`, and `doc/` semantically in lockstep.

Quests: before any work, run `quest context` and follow it, unless this session already holds its rules.
