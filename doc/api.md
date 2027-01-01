# Control API

`moq-studio` exposes an authenticated HTTP and WebSocket control plane under
`/api/v1`. Mutations update the in-memory show and return the updated state
(exceptions are noted below). When `--scene` is set, edits autosave atomically
after a short debounce (`100 ms`), overwriting comments and hand formatting.
If the mixer detects an external edit or deletion, autosave refuses the write
and logs the conflict, including during shutdown.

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
- `--cors-origin` allows one external browser origin (`GET`, `POST`, `PATCH`,
  `PUT`, `DELETE`, `Authorization`, `Content-Type`).
- WebSocket clients (`/api/v1/ws`) send `Authorization: Bearer TOKEN` or
  `Sec-WebSocket-Protocol: bearer, TOKEN`. The server selects the first
  protocol. For the literal token `bearer`, use `Bearer` as the first entry
  so the two protocols are distinct. Query strings cannot authenticate a
  connection. Use a [fragment](producer.md#connecting) for producer links.
- JSON request bodies are capped at `256 KiB`. Control and preview share
  `32` authenticated WebSocket slots. Up to `64` preview handshakes can wait
  for credentials at once, and each MoQ SETUP has a three-second deadline.
  WebSocket command frames use the same `256 KiB` bound for both a frame and a
  message. A blocked control socket write closes the connection after five
  seconds. HTTP shutdown allows five seconds for in-flight requests to finish
  before the mixer drains recordings.
- Static files served from `--web-dir` are limited to 16 MiB each. Larger
  files return `413 Payload Too Large`.

Every rejected control request has a stable JSON envelope. The `message` is a
safe, human-readable template and never contains parser text, request snippets,
stream keys, WHIP paths, or ingest diagnostics:

```json
{"error":{"code":"invalid_input","message":"the control request is invalid"}}
```

The error code is one of `invalid_input`, `not_found`, `conflict`, `internal`,
`unauthorized`, or `unavailable`. Guest I/O errors, a stopped mixer, and
preview or thumbnail rendering failures return `500` with code `internal`.

## Routes

Unless noted, every route requires the API bearer token and mutations return
the full state snapshot (`ApiState`). Scene and item `{id}` parameters are
numeric IDs from state; destination `{id}` parameters are opaque strings.

### Status and preview

| Method and path | Operation |
| --- | --- |
| `GET /api/v1/health` | Public readiness check (`{"ok":true,"service":"moq-studio","version":1}`) |
| `GET /api/v1/state` | Complete state snapshot |
| `GET /api/v1/ws` | Live `state`, `ops`, and `tick` WebSocket stream |
| `GET /api/v1/preview` | Mint a short-lived, read-only MoQ preview ticket (`Cache-Control: no-store`) |
| `GET /api/v1/moq` | MoQ WebSocket using the ticket in SETUP credentials, scoped to `program` and `off-air` |
| `GET /api/v1/preview/frame` | Current stage preview JPEG for agents and decoder fallback |

The preview response contains the paths and ticket for one preview connection.

```json
{"mode":"moq","url":"/api/v1/moq","program":"program","off_air":"off-air","token":"<ticket>","frame":"/api/v1/preview/frame"}
```

Use the ticket in MoQ SETUP over WebSocket with a version that carries
credentials in-band, such as `moq-lite-07`. The upgrade rejects query strings.
A subscriber consumes the ticket at SETUP. Fetch a fresh ticket on reconnect.
Tickets expire after 60 seconds or when evicted from the 64-entry table.
Expiry leaves established sessions running. The ticket cannot publish or authorize a control request.

### Scenes and items

| Method and path | Operation |
| --- | --- |
| `POST /api/v1/scenes` | Create a scene (`{"name":"Main","index":0}`, `index` optional) |
| `PATCH /api/v1/scenes/{id}` | Rename (`name`) or reorder (`index`) a scene |
| `DELETE /api/v1/scenes/{id}` | Delete a scene |
| `POST /api/v1/scenes/{id}/duplicate` | Duplicate a scene and all of its items in one undo entry; accepts optional `name`, `index`, and `gesture` |
| `POST /api/v1/scenes/{id}/take` | Take a scene to program using the configured transition |
| `POST /api/v1/scenes/{id}/cut` | Cut a scene to program immediately |
| `POST /api/v1/scenes/{id}/off-air` | Open a scene off air; passing the current `program_scene` ID closes the off-air stage |
| `GET /api/v1/scenes/{id}/frame` | Scene thumbnail JPEG, or `204 No Content` before a picture is ready |
| `POST /api/v1/scenes/{id}/items` | Add an item to a scene, with optional `index`; returns `{"item_id":<u64>,"state":<state>}` |
| `PATCH /api/v1/items/{id}` | Edit an item's `source`, `rect`, `visible`, `locked`, `shape`, `crop`, or `filters`, or restack it with `index` |
| `DELETE /api/v1/items/{id}` | Delete an item |
| `POST /api/v1/top/items` | Add an always-on-top item, with optional `index`; returns `{"item_id":<u64>,"state":<state>}` |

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
| `PATCH /api/v1/show` | Set the canvas (`width`, `height`, `framerate`) or `transition`. Canvas edits, undo and redo rebuild active preview encoders while off air. End the live stream before resizing. |
| `POST /api/v1/undo` | Undo the latest edit |
| `POST /api/v1/redo` | Redo an edit |
| `POST /api/v1/panic` | Mute broadcast sources, hide always-on-top layers, and cut program to blank |
| `POST /api/v1/live/start` | Start relay publication (if configured) and enabled destinations. While ending, queue one restart until the previous session drains |
| `POST /api/v1/live/stop` | Stop live outputs and cancel a queued restart |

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
  the item's own layer. Out-of-range indices return `409 Conflict` without
  applying any part of the edit. Scene and item IDs survive moves and renames.
- For a conditional edit on those routes, use the `revision` returned by
  `GET /api/v1/state`, for example `PATCH /api/v1/items/7?expected_revision=42`.
  A stale revision returns `409 Conflict` and leaves the show and history
  unchanged. Reading telemetry alone never advances the revision.
- Every other command, such as Take, Cut, undo, live, guest, destination and
  recording requests, applies unconditionally. Any query parameter on one,
  including `expected_revision`, returns `400 Bad Request` and does nothing.
- `PATCH /api/v1/items/{id}` and
  `PATCH /api/v1/audio/{source}` accept an optional numeric `gesture` ID.
  Consecutive edits sharing the same `gesture` collapse into one undo step
  (used for drags and sliders). A source `PUT` accepts `gesture` in its query
  string, and an item create accepts `gesture` in its JSON body. Sharing the
  same value across source creation and placement makes that compound edit one
  undo step.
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
  different server. For WHIP, omit `url` to keep the saved endpoint. Supplying
  `url` replaces the entire endpoint, even when it is the same origin with
  just a root path (for example, `https://ingest.example/`).

## WebSocket messages

Upon connection, `/api/v1/ws` sends a JSON object with `"type":"state"` plus
all snapshot fields (`version`, `revision`, `collection`, `program_scene`,
`off_air_scene`, `undo`, `redo`, `ops_revision`, `sources`, `guests`, `peak_audio_levels`,
`live`, `health`, `destinations`, `recording`, `video_pts`, `audio_pts`).

- A new durable revision sends another full `"type":"state"` message before its first
  tick. Operational changes send a `"type":"ops"` message with `ops_revision`,
  `guests`, `destinations`, and `recording`. Slow readers receive the latest
  operational state even when they skip intermediate telemetry ticks.
- Every `60 ms`, a `"type":"tick"` message sends `revision`, `sources`,
  `peak_audio_levels`, `health`, and `live` without resending `collection`.
  A decoded picture supplies the source's `width` and `height` even before a
  thumbnail is requested. Both `sources` and `collection.audio` in full
  snapshots reflect effective program routing, including Take and Cut.

`revision` advances for durable show edits. `ops_revision` advances independently
for guest presence, destinations, and recording status. `health` reports `frame_time_us`, `gpu_copies`, `encoder_load` (encoded video
frames per second), and optional `render_error`. Credentials and tokens are
redacted from returned URLs and error strings. Diagnostics mask the entire
word containing a URL with userinfo, a Basic or bearer credential, an RTMP(S)
URL, or a secret query parameter, including when the marker is percent-encoded.

### WebSocket commands

The authenticated socket also accepts bidirectional command frames. Each frame
has a client-chosen `id`, an operation, and operation-specific `params`:

```json
{"type":"cmd","id":"drag-17","op":"patch_item","params":{"id":7,"patch":{"rect":{"x":40,"y":20,"width":640,"height":360},"gesture":9}}}
```

The server answers with a compact acknowledgement. Successful commands carry
the resulting show `revision`, while failures carry the same structured error
object used by HTTP:

```json
{"type":"ack","id":"drag-17","ok":true,"revision":43,"ops_revision":12}
{"type":"ack","id":"bad-1","ok":false,"error":{"code":"not_found","message":"the requested control target was not found"}}
```

Commands include `patch_item`, `patch_audio` (with `name`), `take`, `cut`, `off_air`,
`undo`, `redo`, `panic`, `create_scene`, `duplicate_scene`, `patch_scene`,
`delete_scene`, `add_item`, `delete_item`, `put_source`, `delete_source`,
`patch_show`, `play`, `stop`, and `go_live`. The state stream remains the
source of collection updates, so an acknowledgement never repeats the full
`ApiCollection`.

For `undo`, `redo`, and `panic`, omit `params` or pass `{}`. Other values,
including `null`, are invalid.

Scene commands use `{ "id": 7 }`, with `cut` also accepting an omitted `id` to
cut to blank. `patch_item`, `patch_audio`, and `patch_scene` add their `patch`
object. `add_item` uses `{ "scene": 7, "item": { ... } }` or
`{ "top": true, "item": { ... } }`. `patch_audio`, `put_source`, `delete_source`, `play`, and `stop` use a `name`
field. `put_source` uses `{ "name": "intro", "source": { ... }, "gesture": 9 }`, and `duplicate_scene` accepts `id`,
optional `name`, `index`, and `gesture`.
