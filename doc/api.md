# Control API

`moq-studio` exposes an authenticated HTTP and WebSocket control plane under
`/api/v1`. Mutations update the in-memory show and return the updated state
(exceptions are noted below). When `--scene` is set, edits autosave atomically
after a short debounce (`100 ms`), overwriting comments and hand formatting; if
the file changed outside the mixer, autosave refuses the write and logs the
conflict.

The producer page (`js/studio`) uses only this API, so scripts and agents can
automate every operation.

## Authentication and limits

Send the bearer token in the `Authorization` header:

```sh
curl -H 'Authorization: Bearer TOKEN' http://127.0.0.1:8080/api/v1/state
```

- `GET /api/v1/health` is public and returns
  `{"ok":true,"service":"moq-studio","version":1}`.
- Loopback listeners generate a token if `--api-token` / `MOQ_STUDIO_TOKEN` is
  unset. Non-loopback listeners require an explicit token and either
  `--tls-cert` + `--tls-key` or `--allow-insecure-http`.
- An explicit API token must contain 1–256 ASCII bytes from
  [RFC 9110 `tchar`](https://www.rfc-editor.org/rfc/rfc9110#section-5.6.2).
  Letters, digits and `` !#$%&'*+-.^_`|~ `` are allowed. The mixer rejects
  whitespace (including a trailing newline) at startup. The length limit
  applies only to the API token.
- `--preview-token` authenticates read-only access to `GET /api/v1/preview` and
  `GET /api/v1/preview/frame` (the API token also works on those routes).
- `--cors-origin` allows one external browser origin (`GET`, `POST`, `PATCH`,
  `PUT`, `DELETE`, `Authorization`, `Content-Type`).
- WebSocket clients (`/api/v1/ws`) send `Authorization: Bearer TOKEN` or
  `Sec-WebSocket-Protocol: bearer, TOKEN`. The server selects the first
  protocol. For the literal token `bearer`, use `Bearer` as the first entry
  so the two protocols are distinct. Query strings cannot authenticate a
  connection. Use a [fragment](producer.md#connecting) for producer links.
- JSON request bodies are capped at `256 KiB`. At most `32` WebSocket clients
  may connect simultaneously.

## Routes

Unless noted, every route requires the API bearer token and mutations return
the full state snapshot (`ApiState`). Scene and item `{id}` parameters are
numeric IDs from state; destination `{id}` parameters are opaque strings.

### Status and preview

| Method and path | Operation |
| --- | --- |
| `GET /api/v1/health` | Public readiness check (`{"ok":true,"service":"moq-studio","version":1}`) |
| `GET /api/v1/state` | Complete state snapshot |
| `GET /api/v1/ws` | Live `state` and `tick` WebSocket stream |
| `GET /api/v1/preview` | Preview descriptor (`mode`: `"moq"` or `"frame"`, `Cache-Control: no-store`); accepts API or preview token |
| `GET /api/v1/preview/frame` | Current stage preview JPEG; accepts API or preview token |

### Scenes and items

| Method and path | Operation |
| --- | --- |
| `POST /api/v1/scenes` | Create a scene (`{"name":"Main","index":0}`, `index` optional) |
| `PATCH /api/v1/scenes/{id}` | Rename (`name`) or reorder (`index`) a scene |
| `DELETE /api/v1/scenes/{id}` | Delete a scene |
| `POST /api/v1/scenes/{id}/take` | Take a scene to program using the configured transition |
| `POST /api/v1/scenes/{id}/cut` | Cut a scene to program immediately |
| `POST /api/v1/scenes/{id}/off-air` | Open a scene off air; passing the current `program_scene` ID closes the off-air stage |
| `GET /api/v1/scenes/{id}/frame` | Scene thumbnail JPEG, or `204 No Content` before a picture is ready |
| `POST /api/v1/scenes/{id}/items` | Add an item to a scene; returns `{"item_id":<u64>,"state":<state>}` |
| `PATCH /api/v1/items/{id}` | Edit an item's `source`, `rect`, `visible`, `locked`, `shape`, `crop`, or `filters`, or restack it with `index` |
| `DELETE /api/v1/items/{id}` | Delete an item |
| `POST /api/v1/top/items` | Add an always-on-top item; returns `{"item_id":<u64>,"state":<state>}` |

Item IDs are unique across scenes and the always-on-top list. For both kinds,
use `PATCH` and `DELETE` on `/api/v1/items/{id}`. Only creation needs a layer.

### Sources and audio

| Method and path | Operation |
| --- | --- |
| `PUT /api/v1/sources/{name}` | Add or replace a source definition |
| `DELETE /api/v1/sources/{name}` | Delete a source |
| `GET /api/v1/sources/{name}/frame` | Source thumbnail JPEG, or `204 No Content` before a picture is ready |
| `POST /api/v1/sources/{name}/play` | Start or restart a media source |
| `POST /api/v1/sources/{name}/stop` | Stop a media source |
| `PATCH /api/v1/audio/{source}` | Set `heard`, `gain`, `muted`, `pan`, or `delay` (ms integer or duration string up to `2s`) |

### Show, history, and live control

| Method and path | Operation |
| --- | --- |
| `PATCH /api/v1/show` | Set canvas (`width`, `height`, `framerate`; rejected while live or while a watched private MoQ preview keeps the program encoder open without an active recording) or `transition` |
| `POST /api/v1/undo` | Undo the latest edit |
| `POST /api/v1/redo` | Redo an edit |
| `POST /api/v1/panic` | Mute broadcast sources, hide always-on-top layers, and cut program to blank |
| `POST /api/v1/live/start` | Start relay publication (if configured) and enabled destinations |
| `POST /api/v1/live/stop` | Stop live outputs |

### Guests

| Method and path | Operation |
| --- | --- |
| `POST /api/v1/guests/invite` | Mint a private invite link (`{"name":"Alice"}`); returns `{"name","generation","expires","link"}` (`Cache-Control: no-store`) |
| `DELETE /api/v1/guests/{name}` | Remove guest from every layer, silence them, and stop token renewal |

### Destinations and recording

| Method and path | Operation |
| --- | --- |
| `POST /api/v1/destinations` | Add an RTMP, RTMPS, or WHIP destination |
| `PATCH /api/v1/destinations/{id}` | Update a destination (see [Outputs](#outputs)) |
| `DELETE /api/v1/destinations/{id}` | Remove a destination |
| `POST /api/v1/recording/start` | Start local fMP4 recording |
| `POST /api/v1/recording/stop` | Stop local recording |

## Editing a scene

Create a source, create a scene, and add an item (`rect` is in canvas pixels;
items draw back to front):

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

- Scene and item creation, updates and deletion, source PUT and DELETE, and
  audio and show PATCH apply to the latest show when the mixer processes the
  request. A patch changes only the supplied fields. Unknown JSON fields and
  unknown edit query parameters return `400 Bad Request`. For example, send
  `{"muted":true}` for audio and `{"width":1280,"height":720}` for the show.
- Indices are zero-based. A new scene can be inserted at the scene count to
  append it. A reorder must target an existing position in the scene list or
  the item's own layer. Out-of-range indices return `400 Bad Request` without
  applying any part of the edit. Scene and item IDs survive moves and renames.
- For a conditional edit on those routes, use the `revision` returned by
  `GET /api/v1/state`, for example `PATCH /api/v1/items/7?expected_revision=42`.
  A stale revision returns `409 Conflict` and leaves the show and history
  unchanged. Reading telemetry alone never advances the revision.
- `PATCH /api/v1/items/{id}` and
  `PATCH /api/v1/audio/{source}` accept an optional numeric `gesture` ID.
  Consecutive edits sharing the same `gesture` collapse into one undo step
  (used for drags and sliders).
- Setting `{"heard":true}` puts an audio source into the program mix. Clearing
  `heard` (`{"heard":false,"muted":true}`) requires `"muted":true` in the same
  request.

## Outputs

RTMP/RTMPS stream keys and full WHIP URLs are stored in the private
destinations file and never echoed back in state snapshots or errors.

```sh
curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"rtmp","url":"rtmps://ingest.example/live","stream_key":"STREAM_KEY","name":"Primary","audio":"aac","encode":{"lines":720,"framerate":30,"bitrate":3000}}'

curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"whip","url":"https://ingest.example/whip/SESSION_TOKEN","name":"WebRTC"}'
```

- Use `"kind":"rtmp"` for both `rtmp://` and `rtmps://`.
- WHIP requires `"audio":"opus"`.
- Only destinations with `"enabled":true` connect on `POST /api/v1/live/start`.
- In `PATCH /api/v1/destinations/{id}`, supplying `encode` replaces the entire
  video settings object (omitted fields revert to defaults). Changing an RTMP
  server `url` requires a fresh `stream_key`; the old key is never reused on a
  different server.

## WebSocket messages

Upon connection, `/api/v1/ws` sends a JSON object with `"type":"state"` plus
all snapshot fields (`version`, `revision`, `collection`, `program_scene`,
`off_air_scene`, `undo`, `redo`, `sources`, `guests`, `peak_audio_levels`,
`live`, `health`, `destinations`, `recording`, `video_pts`, `audio_pts`).

- A new revision sends another full `"type":"state"` message before its first
  tick. Slow readers can skip intermediate revisions.
- Every `60 ms`, a `"type":"tick"` message sends `revision`, `sources`,
  `peak_audio_levels`, `health`, and `live` without resending `collection`.
  A decoded picture supplies the source's `width` and `height` even before a
  thumbnail is requested. Both `sources` and `collection.audio` in full
  snapshots reflect effective program routing, including Take and Cut.

`health` reports `frame_time_us`, `gpu_copies`, `encoder_load` (encoded video
frames per second), and optional `render_error`. Credentials and tokens are
redacted from returned URLs and error strings.
