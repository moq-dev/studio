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
reverse proxy terminates TLS. `--web-dir js/studio/dist` serves the
[producer page](#producer-page) and guest page from the same address.
Pass `--relay URL` for the program relay, which is redialed until it answers.
`--preview-relay URL` with `--preview-token` publishes a private producer
preview, once the relay proves that a session without the token cannot read it.
Until then, producers get JPEG frames.

## What works today

- [moq-scene](rs/moq-scene) composites scenes on the GPU without a window.
- [moq-egress](rs/moq-egress) sends media to RTMP, RTMPS and WHIP servers.
- [moq-studio](rs/moq-studio) builds and tests the mixer components, including
  guest rooms, audio mixing, encoder sharing and fragmented MP4 recording.
- [js/studio](js/studio) is the web app, with the [producer page](#producer-page)
  at `/` and the guest page at `/join/`.

Scene files use one canvas per show. Audio settings are per source, and a
source enters the program mix only when its `heard` setting is true and it is
not muted. Vertical shows keep their canvas orientation when they are encoded.

## Producer page

Build the web app and let the mixer serve it, then open the URL the mixer prints.

```sh
bun install --frozen-lockfile
bun run --cwd js/studio build
moq-studio --scene show.toml --web-dir js/studio/dist
```

A page hosted elsewhere controls any mixer that allows it with
`--cors-origin https://studio.example`. Open the page and type the mixer's
address and token, or link straight to it with
`https://studio.example/#mixer=https://mixer.example:8080&token=TOKEN`. The page
drops the token from its address and remembers it until the tab closes.

- **Stage.** Drag a layer to move it and its handles to resize it. Hold Shift
  to stretch it, Alt to crop it, or Ctrl to stop it snapping. The program plays over MoQ with
  `--preview-relay`, and as JPEGs without it or while a scene is open off air.
- **Scenes.** Click a scene to take it with the show's transition, or cut to it.
  The pencil opens a scene off air, where viewers see no edits until you take it.
- **Layers and sound.** The speaker button puts a source in the program mix or
  silences it. A source silenced there stays silent through scene changes.
  Layers under *Always on top* are live over every scene.
- **Guests.** Invite a guest by link or QR code, watch them in the greenroom
  and add them to a scene. **Join as host** puts your own camera, microphone
  and screen in the room. Both need `--room`.
- **Outputs.** Go Live, REC and Destinations control streaming and recording.
  **Panic** silences every input, hides the layers on top and cuts to blank.

| Key | Action |
| --- | --- |
| `1` to `9` | Take a scene |
| `Ctrl+Z`, `Ctrl+Shift+Z` | Undo, redo |
| Arrows, `Shift` + arrows | Nudge the selected layer |
| `Ctrl+D`, `Delete` | Duplicate or remove the selected layer |
| `Esc` | Deselect |

The page uses only the control API, so scripts can do the same.

- `PATCH` on `/api/v1/items/{id}`, `/api/v1/top/items/{id}` and
  `/api/v1/audio/{source}` takes an optional `gesture` number. Consecutive
  edits with the same number undo as one.
- `GET /api/v1/scenes/{id}/frame` and `GET /api/v1/sources/{name}/frame` return a
  small JPEG of a scene or source, even one no layer shows. They answer `204`
  until there is a picture.
- `sources` in state includes the `width` and `height` of each picture once known.

## Direct streaming and recording

You can stream to RTMP, RTMPS and WHIP servers and record locally without
`--relay`. Send the API bearer token in the `Authorization` header. To add a
destination, `POST /api/v1/destinations` with one JSON object per server.

```json
{"kind":"rtmp","url":"rtmps://example.org/live","stream_key":"YOUR_KEY","audio":"aac","encode":{"lines":720,"framerate":30,"bitrate":3000}}
```

```json
{"kind":"whip","url":"https://example.org/whip/YOUR_TOKEN"}
```

Destinations default to enabled, with Opus audio and H.264 video at 1080p,
up to 60 fps and 6000 kb/s. Matching video settings share an encoder. Only
RTMP and RTMPS accept `"audio":"aac"` on Linux, macOS and Windows. The relay,
WHIP and recordings use Opus.

- `POST /api/v1/live/start` starts all enabled destinations and the configured
  relay. `POST /api/v1/live/stop` ends the stream.
- `GET /api/v1/state` and WebSocket state updates include `destinations` with
  each server's `id`, settings, connection `state` and `error`. Stream keys and
  WHIP URLs stay private.
- `PATCH /api/v1/destinations/{id}` changes supplied fields, for example
  `{"name":"Backup","enabled":false}`. A supplied `encode` object replaces the
  video settings. Supply a fresh key when changing RTMP servers.
  `DELETE /api/v1/destinations/{id}` removes a destination. Changes apply live.

The mixer loads and atomically updates a separate file beside the scene,
such as `show.destinations.toml` for `show.toml`. Without a scene file,
shows run from the same directory share `./show.destinations.toml`. Use
`--destinations FILE` to choose another path. Restart after manual edits
to load them before using the API. The file holds plaintext credentials with
mode `0600` on Unix. The mixer refuses to start with it inside `--web-dir`.
Share only the scene file.

`POST /api/v1/recording/start` and `POST /api/v1/recording/stop` control
recording independently of the stream. Watch `recording.done` and
`recording.files` in state for finalization and file errors. The mixer writes
fragmented MP4 with the program's canvas H.264 and Opus tracks under
`--recordings DIR` (default `./recordings`). Completed fragments survive an
interruption. Going live or ending a stream keeps the same file. Changing
canvas size or frame rate off air starts a new segment. Files use UTC names
like `show-2026-12-28T11-20-30Z.mp4` with `-2`, `-3` and so on to avoid overwrites.

## Guest invitations

Start a mixer with a room under the relay's show path.

```sh
moq-studio --scene show.toml --relay https://relay.example/show --room guests --room-key room.jwk
```

Give the mixer permission to subscribe to the room and publish the show.
Configure the relay's auth server to trust the public half of an ES256 key
scoped to `show/guests`, with publish and subscribe rights inside that room.
Reserve the room for these signed invites. The mixer rejects unscoped keys
and grants that reach outside the room.

Omit `--room-key` to generate and reuse `.moq-studio/show.toml/room.jwk`
beside the show, or `.moq-studio/room.jwk` in the working directory without a
scene file. Keep this private key outside `--web-dir`. Install the generated
`public/<kid>.jwk` from the same directory in the auth server's key directory.
The mixer redials while it waits for the relay to trust that key.

Use the producer bearer token for these controls.

- `POST /api/v1/guests/invite` with `{"name":"Alice"}` returns `name`,
  `generation`, `expires` (Unix seconds) and a private `link`. The fragment
  carries the guest token. Share it only with the invitee. Links use
  `https://join.studio.moq.dev/` even with `--web-dir`. Set
  `--join-page https://your-host.example/join/` to override it.
- `GET /api/v1/state` and WebSocket state messages include `guests`, keyed by
  name, with `generation`, `invited`, `camera`, `screen`, `removed` and
  `renewal` (`idle`, `connecting`, `active`, `failed` or `revoked`). Invite
  links never appear there.
- Camera and screen broadcasts become separate sources with no placement
  and silent audio. Editing off air keeps them silent. Take, Cut, direct
  placement on program or `PATCH /api/v1/audio/{source}` with `{"heard":true}`
  brings them into the mix. A producer mute persists through scene changes.
  A fresh invite clears off-air audio for a returning guest. A brief
  reconnect preserves the current mix.
- `DELETE /api/v1/guests/{name}` removes both sources from every layer,
  silences them and stops renewal and the return feed. Revocations persist
  beside the key in `room.guests.toml` for `room.jwk`. Reinviting advances the
  generation. Previously issued tokens can still publish until expiry.

`--guest-expiry` defaults to `4h` with a minimum of `1m`. While the guest's
camera broadcast is present, the mixer renews their token in band every half
expiry. A separate room session publishes live program video once at
`.program` and a private 64 kbps Opus mix at `.return/<name>/<generation>`.
Each guest hears the program minus their own microphone, including their
screen audio. Audio continues when the show is off air.

Run `just join` in the development shell to serve the web app locally with live
reload. Joining a room requires an invitation and a relay. The guest page shows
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

`just render-sw` runs the compositor, H.264 probe, loopback streaming and
recording tests on Mesa's software Vulkan driver with OpenH264. It needs
neither a GPU nor a display.
