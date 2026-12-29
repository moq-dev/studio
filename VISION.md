# Vision: MoQ Studio

**A headless GPU live mixer and thin web studio built on MoQ.**

MoQ Studio (`moq-dev/studio`) separates live show mixing from desktop capture.
One headless `moq-studio` process composes a show on a local or cloud GPU,
while producers and guests connect from a browser. Native desktop capture
stays in [`moq-dev/obs`](https://github.com/moq-dev/obs) and `moq-cli`, and
media, capture, codec, audio, catalog, and transport improvements land upstream
in [`moq-dev/moq`](https://github.com/moq-dev/moq) first.

## North Star

- **Headless single-show GPU mixer.** One `moq-studio` process runs one show
  locally or in a cloud container—isolating GPU and encoder state per show and
  scaling cleanly without a desktop windowing stack. `rs/moq-scene` stays
  UI-free so headless renderers and tests reuse the same compositor.
- **API-first production for humans, scripts, and agents.** The web producer
  page (`js/studio`) is a plain client of the authenticated HTTP and WebSocket
  JSON control API. Anything a producer clicks can be automated from a script
  or AI co-producer, backed by credential-free versioned `show.toml` files.
- **Simple, direct show ergonomics.** One directly editable stage with an
  off-air escape hatch, per-source audio controls (`heard`, `gain`, `muted`,
  `pan`, `delay`) alongside layers instead of a separate routing matrix, and
  private browser guest links/QR codes with automatic mix-minus return feeds.
- **MoQ-native outputs plus direct legacy egress.** Publish simulcast H.264 +
  Opus over MoQ while fanning out directly to RTMP, RTMPS (Opus or AAC), and
  WHIP (Opus) via `rs/moq-egress` with shared video encoders, plus crash-safe
  local fMP4 recording—even without a MoQ relay configured.
- **Measured GPU performance.** Optimize for frame time, GPU copies, and
  encoder load (direct planar YUV compositing, lazy source pulls, single-submit
  GPU export) rather than speculative features.

## Anti-Goals

- **No native desktop GUI or OS capture stack.** No `egui` app, Electron,
  webview shell, CEF browser sources, virtual cameras, global OS hotkeys, OS
  device capture (PipeWire/ALSA/portals), or desktop installers.
- **No plugin ABIs** (native, WASM, VST3, CLAP).
- **No multi-tenant hosted SaaS in this repo.** No managed fan-out control
  plane, billing, multi-show muxing in one process, or per-viewer telemetry.
- **No feature-graveyard bloat.** No multi-bus audio DAGs, local per-source
  ISO recording, dual-format or failover complexity before real demand, or
  unneeded filter/transition zoos.
- **No pre-1.0 compatibility shims.** Studio is unreleased; prefer clean
  long-term shapes over legacy migrations or defensive machinery.
