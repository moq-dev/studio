# MoQ Studio

MoQ Studio is a headless GPU mixer for live shows. A `moq-studio` process
loads a scene file, composites the program, and exposes a small HTTP and
WebSocket control API. Producers use the web studio, while guests join from a
browser link. The same program can publish over MoQ, send RTMP, RTMPS, or WHIP
outputs, and record a fragmented MP4 file.

The repository is split into three parts.

- [`rs/moq-studio`](rs/moq-studio) owns show state, mixing, guests, recording,
  and the control API.
- [`rs/moq-scene`](rs/moq-scene) is a UI-free scene graph and GPU compositor.
- [`rs/moq-egress`](rs/moq-egress) fans an encoded program out to RTMP, RTMPS,
  and WHIP destinations.
- [`js/studio`](js/studio) contains the producer and guest pages.

## Quick start

The development shell provides Rust, the pinned MoQ checkout, Bun, and the
tools used by the checks.

```sh
git submodule update --init moq
nix develop
bun install --frozen-lockfile
bun run --cwd js/studio build
```

Create a `show.toml` beside the binary. This is a complete, valid scene file
with a color background and a title.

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

Build the page and start the mixer.

```sh
cargo build --locked -p moq-studio
cargo run --locked -p moq-studio -- \
  --scene show.toml \
  --web-dir js/studio/dist
```

The default listener is `127.0.0.1:8080`. The mixer prints a ready URL with a
generated bearer token. Open that URL to load the producer page. A loopback
listener may use the generated token. A non-loopback listener needs an explicit
`--api-token` and TLS, or the deliberate `--allow-insecure-http` policy when a
trusted proxy terminates TLS.

Useful startup options are listed by `moq-studio --help`.

| Option | Purpose |
| --- | --- |
| `--listen ADDR` | Control listener, default `127.0.0.1:8080` |
| `--api-token TOKEN` | Bearer token, or set `MOQ_STUDIO_TOKEN` |
| `--preview-token TOKEN` | Token for a private producer preview |
| `--web-dir DIR` | Serve the producer page and `/join/` from `DIR` |
| `--relay URL` | MoQ relay for the program and remote sources |
| `--preview-relay URL` | Relay used for a private producer preview |
| `--room PATH --room-key FILE` | Enable browser guests in a relay room |
| `--scene FILE` | Load a version 1 scene file |
| `--destinations FILE` | Store output settings and credentials separately |
| `--recordings DIR` | Write recordings here, default `recordings` |
| `--tls-cert PEM --tls-key PEM` | Serve the control API over TLS |
| `--allow-insecure-http` | Explicitly permit non-loopback HTTP |
| `--cors-origin ORIGIN` | Allow one separately hosted producer origin |

## Produce a show

The producer page is an API client. It can create and arrange scenes, place
sources, change the canvas, take or cut a scene, control source audio, invite
guests, start outputs, and start recording. It also shows `frame_time_us`,
`gpu_copies`, and `encoder_load` from the mixer health snapshot.

For a relay-backed show, add `--relay` to the command above. A source with
`kind = "broadcast"` then reads a broadcast path from that relay. The relay is
redialed when it is temporarily unavailable.

For a private MoQ producer preview, pass `--preview-relay` and a distinct
`--preview-token`. The API advertises that preview only after the relay accepts
the isolated read grant. Without it, the producer page uses authenticated JPEG
preview frames.

Native capture can publish into the same relay. The [MoQ OBS plugin](https://github.com/moq-dev/obs)
publishes desktop, camera, and microphone tracks. [`moq-cli`](https://github.com/moq-dev/moq/blob/main/doc/bin/cli.md)
can publish a file or capture device. Its connection flags come before the
verb. For example, the documented file ingest shape is:

```sh
ffmpeg -re -i camera.mp4 -c copy -f mpegts -pes_payload_size 0 -muxdelay 0 - | \
  moq --connect https://relay.example.com/show --broadcast camera.hang import ts
```

Put the resulting path in a scene as `path = "camera.hang"` under the
`[sources.camera]` broadcast source. The relay's auth policy must grant the
publisher and the mixer access to the show path.

## Browser guests

Start the mixer with a relay room and an ES256 room key. The [guest guide](doc/guests.md)
covers key generation, relay authorization, invite links, revocation, and the
mix-minus return feed.

```sh
moq-studio --scene show.toml \
  --relay https://relay.example.com/show \
  --room guests --room-key room.jwk \
  --web-dir js/studio/dist
```

The producer page calls `POST /api/v1/guests/invite` and shows the returned link
or QR code. Guests publish camera and screen broadcasts. The mixer discovers
them as unplaced sources and sends each guest a private program return feed
with that guest's own microphone removed.

## Control API

All routes under `/api/v1` except health require `Authorization: Bearer TOKEN`.
The WebSocket sends a complete `state` message first and then state changes and
periodic `tick` messages. The API guide has the route table and request
examples.

```sh
curl -H "Authorization: Bearer $MOQ_STUDIO_TOKEN" \
  http://127.0.0.1:8080/api/v1/state

curl -X POST \
  -H "Authorization: Bearer $MOQ_STUDIO_TOKEN" \
  -H 'content-type: application/json' \
  http://127.0.0.1:8080/api/v1/live/start
```

The state response includes the collection, runtime source status, guest
roster, destinations, recording files, live state, and health metrics. Secrets
are kept out of responses and redacted from errors.

## Outputs and recordings

Destinations are configured through the API and stored in a private file. An
RTMP destination accepts `rtmp://` or `rtmps://` plus a separate stream key. A
WHIP destination accepts an HTTP(S) ingest URL. Opus is the default audio
codec. AAC is available for RTMP and RTMPS. Matching video settings share one
encoder.

`POST /api/v1/live/start` starts enabled destinations. Recording is independent
of going live. `POST /api/v1/recording/start` writes fragmented MP4 under
`--recordings`; `POST /api/v1/recording/stop` finalizes it. The recording guide
describes destination files, output codecs, segmentation, and failure status.

## Scene files

Scene files are versioned, credential-free TOML. They define one canvas, named
sources, optional audio and video settings, scenes, and an always-on-top layer.
Paths are relative to the scene file. `moq-scene` rejects unknown fields,
missing sources, invalid geometry, unsupported versions, and scene cycles while
loading. See [the scene file guide](doc/scene-file.md) for the schema and more
examples.

## Deployment and checks

Run locally on loopback for development. On a GPU server, bind a private
interface, pass an API token, and provide a certificate and key. Keep the room
key and destinations file outside `--web-dir` and use a firewall or reverse
proxy to restrict access.

```sh
moq-studio --listen 0.0.0.0:8080 \
  --api-token "$MOQ_STUDIO_TOKEN" \
  --tls-cert /etc/moq-studio/cert.pem \
  --tls-key /etc/moq-studio/key.pem \
  --scene /etc/moq-studio/show.toml \
  --web-dir /srv/moq-studio/dist
```

The default build avoids system codec libraries. `just ci` checks the Rust and
web workspaces and exercises optional mixer codecs. `just render-sw` runs the
compositor and encoder probe on software Vulkan, so it does not require a
physical GPU or display.

## Focused guides

- [Control API](doc/api.md)
- [Producer page](doc/producer.md)
- [Scene file](doc/scene-file.md)
- [Guests and mix-minus](doc/guests.md)
- [Egress and recording](doc/egress-and-recording.md)
- [Deployment](doc/deployment.md)
