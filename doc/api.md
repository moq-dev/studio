# Control API

`moq-studio` exposes an authenticated HTTP and WebSocket control plane under
`/api/v1`. The API mutates the in-memory show and returns the resulting state. Edits are
autosaved to the `--scene` file after a short debounce. Autosave serializes the
current collection, so comments and hand formatting are lost. If the file
changes outside the mixer, autosave refuses the write and logs the conflict.
The producer page is one client of this API, so another client can automate the
same operations.

## Authentication

Send the token in an HTTP header.

```sh
curl -H 'Authorization: Bearer TOKEN' http://127.0.0.1:8080/api/v1/state
```

The health route is intentionally public.

```sh
curl http://127.0.0.1:8080/api/v1/health
```

Loopback listeners may use a generated token. A non-loopback listener requires
`--api-token` and either `--tls-cert` with `--tls-key`, or the explicit
`--allow-insecure-http` flag. `--cors-origin` enables one browser origin for a
producer page hosted elsewhere. The bearer token is accepted in the WebSocket
upgrade header. A WebSocket client may also pass it as `?token=` or as a
subprotocol alongside `bearer`.

## Routes

Every route in this table takes the bearer token unless marked public. JSON
mutation routes return the complete state after the edit.

| Method and path | Operation |
| --- | --- |
| `GET /api/v1/health` | Public readiness response |
| `GET /api/v1/state` | Complete state snapshot |
| `GET /api/v1/ws` | State and health updates |
| `GET /api/v1/preview` | MoQ preview descriptor or JPEG mode |
| `GET /api/v1/preview/frame` | Current preview JPEG |
| `POST /api/v1/scenes` | Create a scene with `{ "name": "Main" }` |
| `PATCH /api/v1/scenes/{id}` | Rename or move a scene |
| `DELETE /api/v1/scenes/{id}` | Delete a scene |
| `POST /api/v1/scenes/{id}/take` | Take a scene with the transition |
| `POST /api/v1/scenes/{id}/cut` | Cut a scene to program |
| `POST /api/v1/scenes/{id}/off-air` | Open a scene for editing |
| `POST /api/v1/scenes/{id}/items` | Add an item to a scene |
| `GET /api/v1/scenes/{id}/frame` | Scene thumbnail JPEG |
| `PATCH /api/v1/items/{id}` | Edit or restack an item |
| `DELETE /api/v1/items/{id}` | Delete an item |
| `POST /api/v1/top/items` | Add an always-on-top item |
| `PATCH /api/v1/top/items/{id}` | Edit or restack a top item |
| `DELETE /api/v1/top/items/{id}` | Delete a top item |
| `GET /api/v1/sources/{name}/frame` | Source thumbnail JPEG |
| `PUT /api/v1/sources/{name}` | Add or replace a source |
| `DELETE /api/v1/sources/{name}` | Delete a source |
| `POST /api/v1/sources/{name}/play` | Start a media source |
| `POST /api/v1/sources/{name}/stop` | Stop a media source |
| `PATCH /api/v1/audio/{source}` | Set heard, gain, mute, pan, or delay |
| `PATCH /api/v1/show` | Set canvas or transition |
| `POST /api/v1/undo` | Undo the latest edit |
| `POST /api/v1/redo` | Redo an edit |
| `POST /api/v1/panic` | Mute inputs, hide top layers, and cut blank |
| `POST /api/v1/live/start` | Start enabled relay and egress outputs |
| `POST /api/v1/live/stop` | Stop live outputs |
| `POST /api/v1/guests/invite` | Mint a guest link |
| `DELETE /api/v1/guests/{name}` | Remove a guest, revoke renewal, and remove its sources |
| `POST /api/v1/destinations` | Add an RTMP or WHIP destination |
| `PATCH /api/v1/destinations/{id}` | Update settings. A supplied `encode` replaces all video settings, and a changed RTMP URL needs a new `stream_key` |
| `DELETE /api/v1/destinations/{id}` | Remove a destination |
| `POST /api/v1/recording/start` | Start local fMP4 recording |
| `POST /api/v1/recording/stop` | Stop local recording |

IDs in paths are numeric scene or item IDs returned in state. Destination IDs
are opaque strings returned in the `destinations` array.

## Editing a scene

Create a source, create a scene, and add an item. The `rect` is in canvas
pixels. Items are drawn back to front in each scene.

```sh
BASE=http://127.0.0.1:8080/api/v1
AUTH="Authorization: Bearer $MOQ_STUDIO_TOKEN"

curl -f -X PUT -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/sources/live_label" \
  -d '{"kind":"text","text":"Live","size":48,"color":"#ffffff"}'

scene=$(curl -sS -f -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/scenes" -d '{"name":"Interview"}')
scene_id=$(printf '%s' "$scene" | jq -r '.collection.scenes[-1].id')

curl -f -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/scenes/$scene_id/items" \
  -d '{"source":"live_label","rect":{"x":40,"y":40,"width":400,"height":80}}'
```

`PATCH /items/{id}` and `PATCH /audio/{source}` accept a `gesture` number.
Consecutive edits with the same number are one undo step, which is useful for
pointer drags. A source can be put in the program mix by setting
`{"heard":true}`. Clearing `heard` also requires `"muted":true` in the same
edit.

## Outputs

RTMP and RTMPS keep the stream key in the private destinations file. The API
receives the key only when a destination is added or its server changes.

```sh
curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"rtmp","url":"rtmps://ingest.example/live","stream_key":"STREAM_KEY","name":"Primary","audio":"aac","encode":{"lines":720,"framerate":30,"bitrate":3000}}'

curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"whip","url":"https://ingest.example/whip/SESSION_TOKEN","name":"WebRTC"}'
```

The `kind` for an RTMP destination is `rtmp`; an `rtmps://` URL selects TLS.
WHIP requires Opus audio. Starting live only connects destinations whose
`enabled` setting is true. A PATCH `encode` object replaces the complete video
settings object, so omitted fields return to their defaults. Changing an RTMP
server URL also requires a fresh `stream_key`; the old key is never moved to a
different server.

## WebSocket messages

The first message is a JSON object with `"type":"state"` and the complete
snapshot. A later state change has the same shape and a higher `revision`.
Periodic `"type":"tick"` messages carry `revision`, `sources`,
`peak_audio_levels`, `health`, and `live` without replacing the collection.

The `health` object reports `frame_time_us`, `gpu_copies`, `encoder_load`, and
an optional `render_error`. `recording.files` reports each fMP4 segment and its
`finished` status. Destination and source errors are redacted before they are
returned.
