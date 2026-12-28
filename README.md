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
