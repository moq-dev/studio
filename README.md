# MoQ Studio

MoQ Studio is a headless GPU mixer for live shows. A `moq-studio` process loads
a scene file, composites the program on the GPU, and exposes an authenticated
HTTP and WebSocket control API. Producers use the web studio (`/`), while
guests join from a browser link (`/join/`). One show can publish over MoQ, push
to RTMP, RTMPS, or WHIP ingests, and record a local fragmented MP4.

## Workspace layout

| Package | Role |
| --- | --- |
| [`rs/moq-studio`](rs/moq-studio) | Headless mixer binary: show state, audio/video mixing, guests, recording, and HTTP/WS API |
| [`rs/moq-scene`](rs/moq-scene) | UI-free scene graph, live sources, and `wgpu` GPU compositor |
| [`rs/moq-egress`](rs/moq-egress) | Remuxing fan-out from a MoQ broadcast to RTMP, RTMPS, and WHIP |
| [`js/studio`](js/studio) | Web producer UI (`/`) and browser guest join page (`/join/`) |

## Quick start

The Nix development shell provides Rust, Bun, and the check tooling.

```sh
git submodule update --init moq
nix develop
bun install --frozen-lockfile
bun run --cwd js/studio build
```

Create a `show.toml` with a background and title:

```toml
version = 1

[canvas]
width = 1280
height = 720
framerate = 30

[sources.background]
kind = "color"
color = "#101828"

[sources.title]
kind = "text"
text = "MoQ Studio"
size = 56
color = "#ffffff"

[[scenes]]
name = "Main"
items = [
  { source = "background", rect = { x = 0, y = 0, width = 1280, height = 720 } },
  { source = "title", rect = { x = 64, y = 64, width = 500, height = 80 } },
]
```

Start the mixer serving the built web UI:

```sh
cargo run --locked -p moq-studio -- \
  --scene show.toml \
  --web-dir js/studio/dist
```

On the default loopback listener (`127.0.0.1:8080`), `moq-studio` generates a
bearer token and prints a private URL ending in `/#token=…`. Open it in the
producer tab to connect or reconnect. A non-loopback
listener requires an explicit `--api-token` (or `MOQ_STUDIO_TOKEN`) and TLS, or
`--allow-insecure-http` behind a trusted TLS-terminating proxy.

The producer stage plays `program` and `off-air` over the mixer's
`/api/v1/moq` WebSocket. A reverse proxy must forward WebSocket upgrades for
both that endpoint and `/api/v1/ws`. The stage needs no external relay.
See [Private producer preview](doc/deployment.md#private-producer-preview).

## Startup options

Run `moq-studio --help` for the full usage line. A scene file can be passed
with `--scene FILE` or as a positional argument; omitting it starts with a
blank 1080p30 scene.

| Option | Purpose |
| --- | --- |
| `--listen ADDR` | Control listener (default `127.0.0.1:8080`) |
| `--api-token TOKEN` | Bearer token (or `MOQ_STUDIO_TOKEN`), 1–256 ASCII [HTTP token characters](doc/api.md#authentication-and-limits) |
| `--web-dir DIR` | Serve the producer UI (`/`) and guest page (`/join/`) from `DIR` (16 MiB per file) |
| `--media-dir DIR` | Root for relative `image` and `media` paths without URL schemes (defaults to the scene directory; local files are disabled without a scene or this flag) |
| `--relay URL` | MoQ relay for the program and remote broadcast sources |
| `--room PATH` | Relay room path for browser guests (requires `--relay`) |
| `--room-key FILE` | Scoped ES256 JWK for signing guest tokens (auto-generated if omitted) |
| `--join-page URL` | Guest page embedded in invite links (default `https://join.studio.moq.dev/join/`). HTTP is allowed only on loopback. |
| `--guest-expiry DURATION` | Guest invite and token lifetime (default `4h`, minimum `1m`) |
| `--scene FILE` | Version 1 TOML scene file (also accepted positionally) |
| `--destinations FILE` | Private file for RTMP/WHIP settings and credentials (default `<scene>.destinations.toml`) |
| `--recordings DIR` | Directory for local fMP4 recordings (default `recordings`) |
| `--tls-cert PEM --tls-key PEM` | Serve the control API over TLS |
| `--allow-insecure-http` | Explicitly permit non-loopback HTTP |
| `--allow-private-destinations` | Permit egress dials to private and loopback addresses and restore HTTP(S)_PROXY for WHIP (default policy allows public addresses only) |
| `--cors-origin ORIGIN` | Allow one separately hosted producer origin |

## Key workflows

### Relay sources and native capture

Pass `--relay URL` to connect a show to a MoQ relay. A source with
`kind = "broadcast"` reads a path relative to that relay URL, and the mixer
redials automatically if the relay drops.

Native desktop, camera, and microphone capture stay outside `moq-studio` and
publish into the same relay:

- [MoQ OBS plugin](https://github.com/moq-dev/obs) publishes OBS video and audio tracks.
- [`moq-cli`](https://github.com/moq-dev/moq/blob/main/doc/bin/cli.md) publishes files, streams, or capture devices (connection flags come before the verb):

```sh
ffmpeg -re -i camera.mp4 -c copy -f mpegts -pes_payload_size 0 -muxdelay 0 - | \
  moq --connect https://relay.example.com/show --broadcast camera.hang import ts
```

Reference it in `show.toml` as `kind = "broadcast"` with `path = "camera.hang"`.
The relay's auth policy must grant both the publisher and the mixer access to
the show path.

### Browser guests

Add `--room PATH` (and optionally `--room-key FILE`) alongside `--relay` to
enable browser guests. `POST /api/v1/guests/invite` mints a short-lived link
(which the producer page also renders as a QR code); guests publish camera and
screen broadcasts and receive a private mix-minus return feed with their own
microphone removed. Return audio follows the program video clock across host
sleep and clock drift. See the [Guests and mix-minus guide](doc/guests.md).

### Control API

Send `Authorization: Bearer TOKEN` on control requests under `/api/v1`.
`GET /api/v1/health` is public. Each `/api/v1/moq` preview connection needs
a fresh single-use ticket from `GET /api/v1/preview`. The WebSocket (`/api/v1/ws`) also accepts
`Sec-WebSocket-Protocol: bearer, TOKEN`.
It streams state and accepts compact `{ "type":"cmd", "id", "op", "params" }`
commands with `{ "type":"ack", "id", "ok", "revision", "ops_revision" }` replies. HTTP
remains available for scripts and curl. Rejected requests use structured,
secret-safe `{ "error": { "code", "message" } }` responses.
The socket pushes a full `state` snapshot on connection and on durable show revisions.
Operational guest, destination, and recording changes use an `ops` message with
`ops_revision`. Lightweight `tick` messages carry meters, playback, and source dimensions every 60 ms. Scene,
item, source, audio, and show edits apply to the current revision by default.
Add `?expected_revision=42` to reject an edit if the show has changed.
Other commands, such as Take and Cut, take no query parameters and return `400`
if given one.
Unknown fields return `400`, and out-of-range indices return `409`.
WebSocket `undo`, `redo`, and `panic` accept only empty or omitted `params`.
Server failures during guest operations or frame rendering return `500`.
For both scene and always-on-top items, send `PATCH` and `DELETE` to
`/api/v1/items/{id}`.
See the [Control API](doc/api.md) for creation routes and examples.

```sh
curl -H "Authorization: Bearer $MOQ_STUDIO_TOKEN" \
  http://127.0.0.1:8080/api/v1/state

curl -X POST \
  -H "Authorization: Bearer $MOQ_STUDIO_TOKEN" \
  http://127.0.0.1:8080/api/v1/live/start
```

### Outputs and recordings

Direct RTMP, RTMPS, and WHIP destinations and local fragmented MP4 recording
all read the mixer's local program broadcast, so they work with or without
`--relay`. Matching video settings share one encoder, and secrets stay in the
private destinations file. If you edit or delete that file outside the mixer,
the mixer refuses further destination edits until you restore the original
contents or restart the mixer. The mixer monitors both audio and video for
stalls. A pause doesn't count toward the stall window when media resumes.
Go Live during End Stream waits for the previous session to drain, even if an
encoder fails. See [Egress and recording](doc/egress-and-recording.md).

## Checks

The default build keeps system codec libraries out of the build. From
`nix develop`:

```sh
just ci         # Affected checks, including software rendering on Linux
just ci --all   # Full gate, regardless of changed paths
just test-rust  # Rust tests including adapter-free mixer and API controls
just render-sw  # GPU readback, compositor, encoder, egress, and recorder on software Vulkan
```

## Embedding `moq-scene`

Read a `moq_scene::Collection` with `canvas()`, `transition()`, `sources()`,
`audio()`, `scenes()`, and `top()`. [Edit the scene graph](doc/scene-file.md#editing-in-rust)
with a draft and apply the finished edit. `Compositor::render` detects changes
automatically.

Pass `Compositor::program_frame()` directly to a `Scaler`. The frame carries
its texture and revision together. For asynchronous export, copy the frame
into a reusable `FrameTexture` on the same device. Both `Scaler::new` and
`FrameTexture::new` return an error for zero or oversized dimensions.

Use `source::AudioBus::new(config, start)?` to create the mixer and the stereo
bus for `source::Context::audio`. Call `mixer.advance_to(now)` with the current
absolute `Instant` from the program clock. Run or explicitly fail each driver
returned by `Sources::sync`.
Studio schedules these drivers and the 10 ms audio clock independently of GPU
rendering so a slow video frame doesn't interrupt the mix.
See the [scene integration notes](doc/scene-file.md#running-a-collection-in-rust).

## Documentation

| Guide | Covers |
| --- | --- |
| [Control API](doc/api.md) | Auth, grouped HTTP routes, response shapes, and WebSocket protocol |
| [Producer page](doc/producer.md) | Web studio connection, stage controls, inspector, and shortcuts |
| [Scene file](doc/scene-file.md) | Version 1 TOML schema, sources, filters, audio, and validation |
| [Guests and mix-minus](doc/guests.md) | Room keys, relay auth, invites, revocation, and return feeds |
| [Egress and recording](doc/egress-and-recording.md) | RTMP/RTMPS/WHIP destinations, shared encoding, fMP4 segments, health |
| [Deployment](doc/deployment.md) | Hardware encoder features, TLS, private preview, and server layout |
| [Contributing](CONTRIBUTING.md) | Commits, PR format, merge queue, nightly checks, and bumping `moq` |
| [Vision](VISION.md) | Product direction and anti-goals |

## JPEG attribution

MoQ Studio uses `jpeg-encoder` for preview frames and thumbnails.
This software is based in part on the work of the Independent JPEG Group.
