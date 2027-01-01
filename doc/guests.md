# Guests and mix-minus

Browser guests join a relay room from the `/join/` page. The mixer mints
short-lived room-scoped tokens, discovers each guest's camera and screen
broadcasts, renews tokens in band while they stay in the room, and publishes a
private mix-minus return feed for each guest.

## Configure a room

Pass `--relay` and `--room` (and optionally `--room-key`). Remote relays must
use `https://`; `http://` is permitted only for localhost, private LAN
addresses, or `.local` hosts. Guest token renewal requires `moq-lite-07` on the
relay (`moq-relay` accepts it by default; include `moq-lite-07` if the relay
restricts `--listen-version`), and the relay's auth policy must permit
publishing and subscribing in the room.

The room path must use URL-safe characters (`letters`, `digits`, `-_.~`) that
are not altered by percent-encoding.

```sh
moq auth generate --algorithm ES256 \
  --root show/guests --publish '' --subscribe '' \
  --out /etc/moq-studio/room.jwk \
  --public-dir /etc/moq-auth/keys

moq-studio --scene show.toml \
  --relay https://relay.example.com/show \
  --room guests \
  --room-key /etc/moq-studio/room.jwk \
  --web-dir js/studio/dist
```

- The room key must be **ES256** and scoped strictly inside `<relay-path>/<room>`
  (here `show/guests`). `moq-studio` rejects unscoped or broader keys.
- Install the matching public `<kid>.jwk` in the relay auth server's trusted
  key directory (`--public-dir` above writes it directly).
- If `--room-key` is omitted, `moq-studio` generates and reuses a scoped key
  under `.moq-studio/<scene-filename>/room.jwk` (beside the scene file, or
  `.moq-studio/room.jwk` without `--scene`), writes `public/<kid>.jwk`, and logs
  its path. Keep the key and `.moq-studio/` outside `--web-dir`.
- Revocations and guest generations are stored beside the key in
  `<key-stem>.guests.toml` (for example `room.guests.toml`), so removed guests
  stay revoked across restarts.

Optional flags:

- `--guest-expiry DURATION` — link and token lifetime (default `4h`, minimum
  `1m`).
- `--join-page URL` — guest page embedded in invite links (default
  `https://join.studio.moq.dev/join/`). For self-hosting, point this at your
  `/join/` page over HTTPS. The mixer rejects non-loopback HTTP URLs at startup
  because browsers require a secure context for camera and microphone capture.
  For local testing, use `http://localhost:8080/join/` with
  `--web-dir js/studio/dist`.

## Invite and remove

Guest names must be a single nonempty path segment. They cannot start with
`.` or contain `/`, `\`, `?`, `#`, `*`, or control characters. Only the
`POST /api/v1/guests/invite` response contains the private link. The relay
URL, name, token, and generation stay in the URL fragment so the browser
doesn't send them to the web server or its proxies.

```sh
BASE=https://studio.example/api/v1
AUTH="Authorization: Bearer $MOQ_STUDIO_TOKEN"

curl -sS -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/guests/invite" -d '{"name":"Alice"}'

curl -sS -X DELETE -H "$AUTH" "$BASE/guests/Alice"
```

- Invite response: `{"name","generation","expires","link"}` (`expires` in Unix
  seconds). Invite links never appear in state snapshots.
- Removing a guest takes them off every scene and always-on-top layer, clears
  their `heard` audio flag, projects undo/redo history so undo cannot put them
  back on air, and stops token renewal. An already-issued token stays valid on
  the relay until its expiry.
- Reinviting a removed guest increments their `generation` so tokens from
  before the removal cannot read the new renewals or return feed.

## Sources and mix-minus return feed

Each guest publishes `<name>/camera.hang` and `<name>/screen.hang` inside the
room. The mixer discovers invited guests as unplaced `broadcast` sources. Place
a source in a scene or set `heard = true` through the API to put it in program;
explicit mutes persist across scene changes.

While a guest's camera is online and not removed:

- The mixer publishes fresh tokens every half `--guest-expiry` at
  `.renew/<name>/<generation>`.
- The room session serves the program video broadcast once at `.program` while
  on air, and publishes each guest's private return feed at
  `.return/<name>/<generation>`.
- Each return feed references `.program`'s video renditions (costing no extra
  video encode) and carries a dedicated Opus mix-minus audio track containing
  the program mix **minus that guest's own microphone** (their screen audio, if
  shared, remains in the mix). The mixer encodes audio only while subscribed.
  After a reconnect or host suspend it resumes on the program video clock,
  preserving the current mix.

State snapshots report each guest under `guests.<name>` with `generation`,
`invited`, `camera`, `screen`, `removed`, and `renewal` (`"active"`, `"idle"`,
`"connecting"`, `"revoked"`, or `"failed"`).
