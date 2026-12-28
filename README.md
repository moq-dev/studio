# MoQ Studio

MoQ Studio is moving to a headless GPU mixer with a web interface for
producers and guests. The [roadmap](quest/m0/README.md) describes the plan
for one mixer process per show, controlled over HTTP and WebSocket, with
[MoQ](https://github.com/moq-dev/moq) carrying the media.

The native desktop app, its control socket, virtual cameras and desktop
installers have been retired. Run `moq-studio --scene show.toml` to start the
headless mixer and its authenticated HTTP + WebSocket control API. The default
listener is loopback-only at `127.0.0.1:8080`, with a generated bearer token
printed in the ready URL. Set `MOQ_STUDIO_TOKEN` or pass `--api-token` to use a
fixed token. Non-loopback listeners require an explicit token and TLS
(`--tls-cert` plus `--tls-key`), or `--allow-insecure-http` when a trusted
reverse proxy terminates TLS. `--web-dir` optionally serves the producer page.
Pass `--relay URL` for the program relay, which is redialed until it answers.
`--preview-relay URL` with `--preview-token` publishes a private producer
preview, once the relay proves that a session without the token cannot read it.
Until then, producers get JPEG frames.

## What works today

- [moq-scene](rs/moq-scene) composites scenes on the GPU without a window.
- [moq-egress](rs/moq-egress) sends media to RTMP, RTMPS and WHIP servers.
- [moq-studio](rs/moq-studio) builds and tests the mixer components, including
  guest rooms, audio mixing, encoder sharing and fragmented MP4 recording.
- [js/studio](js/studio) serves the guest page at `/join/`. The root page
  is reserved for producer controls, which are still in development.

Scene files use one canvas per show. Audio settings are per source, and a
source enters the program mix only when its `heard` setting is true and it is
not muted. Vertical shows keep their canvas orientation when they are encoded.

## Guest invitations

Run `just join` in the development shell to serve the web app locally.
Joining a room requires an invitation and a relay. The guest page shows
renewal and return feed errors until they recover or the guest leaves.

On `https://join.studio.moq.dev/`, existing guest invitations at the root
redirect to `/join/` with their fragment intact. If you host the page yourself,
build it with `bun run --cwd js/studio build` after `bun install --frozen-lockfile`.
Serve all of `js/studio/dist` with directory indexes enabled and update any
custom guest URL to end in `/join/`. Camera access requires HTTPS or localhost.

## Build and test on Linux

Install [Nix](https://nixos.org/download/) with flakes enabled and
[Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on the host.
From the repository root, initialize the MoQ dependency and enter the pinned
development shell.

```sh
git submodule update --init moq
nix develop
cargo build --locked -p moq-studio
just ci
just render-sw
```

`just ci` checks and tests the Rust workspace and web app. The mixer
enables NVIDIA codecs by default. CI also checks the build without default
features and exercises the optional OpenH264, VA-API and Vulkan Video features.

`just render-sw` runs the compositor tests and H.264 encoder probe on Mesa's
software Vulkan driver with OpenH264. It needs neither a GPU nor a display.
