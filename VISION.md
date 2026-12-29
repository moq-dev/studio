# Vision: MoQ Studio

**The live broadcast studio OBS and StreamYard cannot build: a headless GPU
mixer, an instant web studio, and a first-class AI/API control plane on MoQ.**

MoQ Studio (`moq-dev/studio`) turns live production into a clean, composable
system: one headless `moq-studio` process composes a show on a local or cloud
GPU, serves producers and browser guests directly from a thin web app
(`js/studio`), publishes native MoQ streams with mix-minus returns, and fans out
to RTMP, RTMPS, and WHIP via [`rs/moq-egress`](rs/moq-egress). Native desktop
capture stays in [`moq-dev/obs`](https://github.com/moq-dev/obs) and `moq-cli`.
Media, capture, codec, audio, catalog, and transport primitives land in
[`moq-dev/moq`](https://github.com/moq-dev/moq) first so the whole ecosystem
compounds together.

## North Star

- **Headless single-show GPU mixer.** One `moq-studio` process owns one show
  locally or in a cloud container—isolating GPU, encoder, and failure blast
  radius per show without a desktop windowing stack. `rs/moq-scene` stays
  strictly UI-free and display-free so headless compositors, tests, and a
  future browser/WASM core reuse the same architecture.
- **Uncompromising GPU and latency performance.** Target **10+ concurrent live
  MoQ video sources at 60–120 fps** in a single work-carrying `queue.submit()`,
  zero redundant full-frame GPU copies (direct planar YUV compositing, lazy
  source pulls, shared GPU export), and **sub-200 ms glass-to-glass** producer
  and guest feedback—measured continuously by frame time, GPU copies, submit
  count, and encoder load.
- **API-first, multiplayer, agent-native production.** `js/studio` is a plain
  client of the authenticated HTTP/WebSocket control API and same-origin
  `/api/v1/moq` preview—no privileged side-channels. Multiple human producers,
  scripts, and autonomous AI co-directors operate the same live show
  concurrently, backed by credential-free versioned `show.toml` files and
  compact revisioned state, ops, and telemetry streams.
- **Effortless live show ergonomics.** One directly editable stage with an
  off-air escape hatch, per-source audio controls (`heard`, `gain`, `muted`,
  `pan`, `delay`) right beside layers instead of a separate routing matrix,
  and one-link / QR browser guests with automatic per-guest mix-minus returns.
- **MoQ-native broadcast superpowers + zero-gateway legacy egress.** Publish
  adaptive simulcast H.264 + Opus over MoQ while pushing directly to RTMP,
  RTMPS (Opus or AAC), and WHIP (Opus) with shared video encoders and
  crash-safe local fMP4 recording—even without a relay. Post-`m0`, push the
  capabilities OBS cannot match: **simultaneous multi-format (16:9 + 9:16)**,
  **hitless active-standby / multi-relay failover**, and **client-side
  WebGPU/WebCodecs stage rendering** so interactive producer editing runs at
  native display frame rate while the server mixer stays authoritative.
- **Provable correctness and fearless iteration speed.** Prove state machines
  exhaustively (`klaw`), hammer scene, edit, and wire invariants with property
  tests and fuzzers, run real GPU, API, and browser smoke tests in the gate,
  and keep blast radius small so agents can ship bold improvements at maximum
  velocity.
- **Clean long-term architecture, ruthlessly pruned.** Studio is pre-1.0.
  Delete dead layers, flags, and seams immediately; rewrite weak foundations
  cleanly instead of bolting on patches or compatibility shims.

## Anti-Goals

- **No native desktop GUI or OS capture stack.** No `egui`, Electron, webview
  shell, CEF browser sources, virtual cameras, global OS hotkeys, OS device
  capture (PipeWire/ALSA/portals), or desktop installers.
- **No plugin ABIs** (native, WASM, VST3, CLAP).
- **No multi-tenant hosted SaaS in this repo.** No managed fan-out control
  plane, billing, multi-show muxing inside one process, or per-viewer
  telemetry.
- **No feature-graveyard bloat.** No multi-bus audio DAGs, local per-source
  ISO recording, or filter/transition zoos.
- **No pre-1.0 compatibility shims or legacy migrations.** Break cleanly toward
  the best long-term shape.
