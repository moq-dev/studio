# Deployment

MoQ Studio runs as a single headless process per show. Keep the scene file and
static web assets readable by the process, and keep all credential files
outside `--web-dir`.

## Local development

The Nix dev shell supplies the pinned Rust and Bun toolchains:

```sh
git submodule update --init moq
nix develop
bun install --frozen-lockfile
bun run --cwd js/studio build
cargo run --locked -p moq-studio -- --scene show.toml --web-dir js/studio/dist
```

On the default loopback listener (`127.0.0.1:8080`), `moq-studio` prints a
ready URL containing its generated bearer token. Set `MOQ_STUDIO_TOKEN` or pass
`--api-token` for a stable token. Use `just join` to run the Vite dev server
for `js/studio`.

## GPU server and encoder features

Install a Vulkan-capable driver and choose the encoder feature matching your
GPU. The default feature enables NVIDIA codecs; add `--no-default-features`
when building without NVIDIA support.

| Feature | Encoder | Build command |
| --- | --- | --- |
| `nvidia` (default) | NVIDIA NVENC/NVDEC (Linux) | `cargo build --locked -p moq-studio` |
| `vaapi` | Intel or AMD VA-API (Linux, loads `libva` at runtime) | `cargo build --locked -p moq-studio --no-default-features --features vaapi` |
| `vulkan-video` | AMD Vulkan Video (Linux) | `cargo build --locked -p moq-studio --no-default-features --features vulkan-video` |
| `openh264` | Vendored software H.264 | `cargo build --locked -p moq-studio --no-default-features --features openh264` |

Bind the API to a private address and terminate TLS in `moq-studio` or at a
trusted reverse proxy:

```sh
moq-studio --listen 0.0.0.0:8080 \
  --api-token "$MOQ_STUDIO_TOKEN" \
  --tls-cert /etc/moq-studio/cert.pem \
  --tls-key /etc/moq-studio/key.pem \
  --scene /etc/moq-studio/show.toml \
  --media-dir /var/lib/moq-studio/media \
  --web-dir /srv/moq-studio/dist \
  --recordings /var/lib/moq-studio/recordings
```

- A non-loopback `--listen` address requires `--api-token` (or
  `MOQ_STUDIO_TOKEN`) and both `--tls-cert` + `--tls-key`, unless
  `--allow-insecure-http` is passed explicitly for a trusted proxy/network.
- Egress dials allow public addresses by default. Pass
  `--allow-private-destinations` to publish to a private or loopback ingest
  service.
- Pass `--cors-origin ORIGIN` when hosting the producer page on a different
  origin.
- Local image and media sources are confined to `--media-dir`. When it is
  omitted, the scene's directory is used. A launch without either `--scene` or
  `--media-dir` refuses local file sources.
- Asset paths are canonicalized and must remain inside the media root. Symlink
  escapes, non-regular files, and the destinations file, room state, and TLS
  key are refused even when they share the root.
- For containers (this repository does not publish a container image yet),
  expose the host Vulkan driver and GPU device, and mount the directories
  containing the scene file, destinations file, room key (or `.moq-studio/`,
  where `room.guests.toml` is written on invites and removals), and
  `--recordings` **writable** (autosave, destination updates, and guest state
  replace files atomically beside their targets). Mount `--web-dir` and TLS
  key files read-only.

Keep these files and directories outside `--web-dir`:

- The destinations file (`*.destinations.toml`, containing RTMP stream keys and
  WHIP URLs)
- The room key (`room.jwk`) and `.moq-studio/` state directory (including
  `room.guests.toml`)
- TLS private keys

## Private producer preview

The producer preview is served on the same control listener at `/api/v1/moq`.
An authenticated `GET /api/v1/preview` mints a short-lived ticket with
`Cache-Control: no-store`. The web studio presents that ticket in MoQ SETUP
credentials and can subscribe only to `program` and `off-air`. No separate
relay or preview credential is needed. Reverse proxies must pass WebSocket
upgrades for `/api/v1/moq` and preserve the `Sec-WebSocket-Protocol` header.
JPEG `/api/v1/preview/frame` remains available for agents and decoder fallback.

## Relay and static web assets

`--web-dir` serves `/` (producer UI) and `/join/` (guest page) from one
process. A self-hosted guest page must be served over HTTPS (or `localhost`) so
browsers allow camera and microphone capture.

## Checks

From `nix develop`:

```sh
just ci         # Run gate tasks affected by the changed paths
just ci --all   # Run the full gate, including optional mixer codecs
just render-sw  # Compositor, encoder smoke test, API, egress, and recorder on software Vulkan
```

`just render-sw` selects Mesa's software Vulkan driver (`lavapipe`) and
OpenH264, so it requires no physical GPU or display.
