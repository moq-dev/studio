# Deployment

MoQ Studio is a single headless process. Keep the scene file and web assets
readable by that process, and keep credentials in private files outside the web
directory.

## Local development

The pinned Nix shell supplies the Rust and web toolchains.

```sh
git submodule update --init moq
nix develop
bun install --frozen-lockfile
bun run --cwd js/studio build
cargo run --locked -p moq-studio -- --scene show.toml --web-dir js/studio/dist
```

The default listener is loopback-only. The ready URL printed by the mixer
contains its generated bearer token. Use `MOQ_STUDIO_TOKEN` or `--api-token` if
scripts need a stable token.

## GPU server

On a server, install a Vulkan-capable driver and choose an encoder feature that
matches it. The default build enables NVIDIA codecs. Intel and AMD VA-API,
AMD Vulkan Video, and software H.264 are opt-in.

| Feature | Encoder | Build command |
| --- | --- | --- |
| default `nvidia` | NVIDIA NVENC/NVDEC on Linux | `cargo build --locked -p moq-studio` |
| `vaapi` | Intel or AMD VA-API on Linux | `cargo build --locked -p moq-studio --features vaapi` |
| `vulkan-video` | AMD Vulkan Video on Linux | `cargo build --locked -p moq-studio --features vulkan-video` |
| `openh264` | Vendored software H.264 | `cargo build --locked -p moq-studio --features openh264` |

Bind the API to a private address and terminate HTTPS at the mixer or a
trusted reverse proxy. A self-built container needs the same Vulkan driver and
device access as a host install. Mount the directories containing the scene and
destinations files as writable, along with the web assets, recording directory,
and other private credential files, then pass the same flags. Autosave and
destination updates replace files atomically beside their targets. This
repository does not publish a container image or a container workflow yet.

```sh
moq-studio --listen 0.0.0.0:8080 \
  --api-token "$MOQ_STUDIO_TOKEN" \
  --tls-cert /etc/moq-studio/cert.pem \
  --tls-key /etc/moq-studio/key.pem \
  --scene /etc/moq-studio/show.toml \
  --web-dir /srv/moq-studio/dist \
  --recordings /var/lib/moq-studio/recordings
```

Without both TLS paths, a non-loopback listener fails unless
`--allow-insecure-http` is present. That flag is for a trusted network or a
proxy that already provides TLS. Use `--cors-origin` when a separately hosted
producer page is allowed to call the API.

Keep these paths out of `--web-dir`.

- The destinations file contains RTMP stream keys and WHIP URLs.
- The room key and its `public/` directory authorize guest publishing.
- TLS private keys authorize the control endpoint.

## Relay and web assets

Use `--relay URL` when the show consumes or publishes MoQ broadcasts. The web
studio is static output from `js/studio`. `--web-dir` serves `/` for producers
and `/join/` for guests from the same process. A self-hosted guest page must be
HTTPS or localhost for browser capture.

## Checks

The default build keeps system codec libraries out of the normal dependency
path. Run the full checks from the development shell.

```sh
just ci
just render-sw
```

`just ci` runs repository checks, web tests, Rust tests, and the optional mixer
codec checks. `just render-sw` selects Mesa's software Vulkan driver and runs
the ignored compositor, encoder, API, egress, and recording tests. It needs no
physical GPU or display.
