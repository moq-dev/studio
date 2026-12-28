# Guests and mix-minus

Guests join a relay room from the web page. The mixer signs short-lived links,
discovers each guest's camera and screen broadcasts, and publishes a private
return feed with that guest's own microphone removed.

## Configure a room

The mixer must connect to an HTTPS relay URL and a room path. Give it an ES256
key whose scope is inside that room and whose auth policy permits publishing
and subscribing there.

```sh
moq-studio --scene show.toml \
  --relay https://relay.example.com/show \
  --room guests \
  --room-key /etc/moq-studio/room.jwk \
  --web-dir js/studio/dist
```

Create the key with the MoQ auth tooling, then install the corresponding public
`<kid>.jwk` file in the relay auth server's trusted key directory. The key
scope must cover `show/guests` and must not reach another room. The studio
rejects an unscoped key.

Omitting `--room-key` makes the studio generate and reuse a key below
`.moq-studio`. With `--scene show.toml`, the default is
`.moq-studio/show.toml/room.jwk`. It also writes `public/<kid>.jwk` and logs
where the relay should trust it. Keep this directory and any explicit key
outside `--web-dir`.

`--guest-expiry` defaults to `4h` and accepts durations no shorter than `1m`.
`--join-page` changes the page embedded in invite links. The default is
`https://join.studio.moq.dev/`. A self-hosted page should use an HTTPS `/join/`
path. Browsers only grant camera access to HTTPS or localhost pages.

## Invite and remove

Use the producer bearer token. The invite response is the only API response
that contains the private link.

```sh
BASE=https://studio.example/api/v1
AUTH="Authorization: Bearer $MOQ_STUDIO_TOKEN"

curl -sS -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/guests/invite" -d '{"name":"Alice"}'

curl -sS -X DELETE -H "$AUTH" "$BASE/guests/Alice"
```

The invite response has `name`, `generation`, `expires` as Unix seconds, and a
`link`. Share the link or its QR code with Alice. Invite links never appear in
state snapshots. Removing a guest removes its sources from every layer,
silences them, stops renewal, and revokes future renewals. Reinviting advances
the generation. An already-issued token remains usable until its expiry.

## Sources and return audio

The guest page publishes `camera.hang` and `screen.hang` below the room. The
mixer adds each as an unplaced broadcast source. Place a source in a scene or
set its audio to `heard = true` through the API to put it in program. A mute is
preserved across scene changes.

While a camera is present, the mixer renews the guest token every half expiry.
The room session publishes a program broadcast at `.program` and a private Opus
return feed at `.return/<name>/<generation>`. The return feed contains the
program mix minus that guest's own microphone, including screen audio. A brief
reconnect keeps the current mix. State snapshots identify each guest by name
with `generation`, `invited`, `camera`, `screen`, `removed`, and renewal status.
