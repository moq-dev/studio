# Vision: MoQ Studio

**Replace OBS—without becoming OBS.**

MoQ Studio (`dev.moq.studio`) is a clean-sheet native streaming studio for Linux, macOS, and Windows designed to let creators drop OBS (`moq-dev/obs` stays the bridge for OBS). It is also the hardest user of [moq-dev/moq](https://github.com/moq-dev/moq): capture, codec, audio, and transport gaps get fixed upstream so the whole ecosystem levels up.

## North Star

- **Standalone OBS replacement, not a MoQ-only toy.** Stream over MoQ *and* directly to RTMP/RTMPS/WHIP ingests (shared encoders, platform AAC) without a gateway or restream server—and eventually without requiring a MoQ relay at all (today Go Live still needs a relay)—plus native virtual cameras for video calls.
- **Simplicity over slop.** Kill the 1990s sixteen-panel cockpit. Use visual-editor ergonomics: one directly editable live picture (with an off-air escape hatch), zero-gate startup, one-click Add/Go Live, crisp icons over raw device strings, and **audio is layers** (meters, mute, volume in the Layers rail—no separate mixer or routing matrix).
- **Native GPU speed a web app cannot touch.** Native Rust (`egui` + `wgpu`, sub-ms UI CPU), zero-copy GPU capture/compositing/encode targeting **10+ sources at 120 fps** in one `queue.submit()`, lock-free UI/compositor separation, zero-copy virtual cameras, global hotkeys over games, capture self-exclusion, and future OS-level capture ergonomics (like auto-following the active game).
- **MoQ-native streams OBS cannot imitate.** Live resolution/FPS/format switches on one timeline, adaptive simulcast, simultaneous **landscape + portrait** in one broadcast, multi-relay failover, and link/QR browser guests with mix-minus return feeds.
- **Kill the "one laptop is the broadcast" axiom (post-m1 bet).** Break OBS's monolith into a MoQ show namespace + self-runnable headless `moq-compositor` for **multiplayer production**, **zero-drop local GPU ↔ cloud/edge failover** on one UTC clock, and **agent-native shows** (extending today's `show.toml` and `--headless`/`--control` with typed MoQ ops for scripts and AI co-producers). No work on this starts until `m0` ships and `m1` lands.
- **Not now (revisit with demand).** Viewer-side composition stays out of `m0`/`m1` until a real player or service needs movable layers; do not keep dead per-source track seams for it now.

## Anti-Goals

- **No Electron, webview UI, or second HTML engine.** CEF is for browser sources (+ native text)—no Blitz/Vello or built-in chat panels.
- **No plugin ABIs** (native, WASM, VST3, CLAP). First-party essentials + browser sources beat a crash-prone plugin surface.
- **No WASM web studio.** Desktop native is the point; any web studio belongs in JS/TS on `@moq/publish`.
- **No hosted service operated from this repo.** No managed fan-out servers, auth/billing, or per-viewer telemetry (a self-runnable headless compositor is in scope post-`m1`).
- **No feature-graveyard bloat.** Cut what creators won't use daily: Studio Mode, Multiview, Scene Graph, `MODS` (being removed in `m0`), Phone Remote, local Replay/Clips/Markers (DVR belongs on a relay/archive), local per-source ISO recording, CPU matting, auto-layout gimmicks, LUT/blend/keyframe/stinger zoos, or lockfile gymnastics.
- **No over-hardening or pre-1.0 shims.** Studio is unreleased; cut cleanly and reject defensive machinery that costs more than it returns.
