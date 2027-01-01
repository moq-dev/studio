# Egress and recording

The mixer can publish the program to a MoQ relay, push directly to RTMP, RTMPS,
and WHIP ingests via `moq-egress`, and record a local fragmented MP4. Direct
destinations and local recording subscribe to the mixer's local program
broadcast, so both work even without `--relay`.

## Destinations

Egress destination dials use a public-address policy by default. This prevents
destination settings from reaching loopback, link-local, or private network
services. Start `moq-studio` with `--allow-private-destinations` only when the
show intentionally publishes to an internal ingest service. The public-only
policy also bypasses `HTTP_PROXY` and `HTTPS_PROXY` for WHIP requests, so use
the flag when an egress network requires an HTTP proxy.

Configure destinations through the [Control API](api.md#destinations-and-recording).
RTMP and RTMPS URLs point at the app path with a separate `stream_key` (or an
embedded key on the URL path, which the mixer splits out). WHIP takes the full
HTTP(S) ingest URL and always uses Opus audio. A trailing slash on an RTMP
app path is optional. On WHIP URLs it identifies a distinct resource. Neither
protocol accepts port zero.

```sh
BASE=http://127.0.0.1:8080/api/v1
AUTH="Authorization: Bearer $MOQ_STUDIO_TOKEN"

curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"rtmp","name":"Primary","url":"rtmp://ingest.example/live","stream_key":"STREAM_KEY","audio":"aac","encode":{"lines":1080,"framerate":30,"bitrate":4500}}'

curl -X POST -H "$AUTH" -H 'content-type: application/json' \
  "$BASE/destinations" \
  -d '{"kind":"whip","name":"WebRTC","url":"https://ingest.example/whip/SESSION_TOKEN"}'

curl -X POST -H "$AUTH" "$BASE/live/start"
```

### Video and audio settings

Destinations with identical `encode` settings share a single video encoder
(even if they use different audio codecs). Settings are validated before saving:

| Field | Default | Allowed values |
| --- | --- | --- |
| `encode.codec` | `"h264"` | `"h264"`, `"h265"`, `"av1"` |
| `encode.lines` | `1080` | Even integer `144..=2160` (short side, preserving canvas aspect ratio) |
| `encode.framerate` | `60` | `1..=240` (capped at canvas frame rate) |
| `encode.bitrate` | `6000` | `100..=100000` kb/s |
| `encode.keyframe` | `"2s"` | `"1s"` to `"10s"` |
| `encode.constant` | `true` | `true` (CBR) or `false` |
| `audio` | `"opus"` | `"opus"` (all destinations) or `"aac"` (RTMP/RTMPS only; software AAC is available on Linux) |

### State and credential storage

State snapshots include each destination's `id`, `name`, `kind`, `enabled`,
`audio`, `encode`, `state` (`"disabled"`, `"off"`, `"connecting"`, `"live"`,
`"retrying"`, or `"failed"`), and a redacted `error`. `url` is included for
RTMP/RTMPS (app path only, no stream key) and omitted for WHIP.

If the program keeps advancing while a destination stops taking media, the
mixer reconnects it. Stall detection follows the best enabled video and audio
renditions selected for that destination. The stall window starts when the
source advances without delivery. On reconnect the mixer waits for the latest
catalog to list every selected kind of media. WHIP retries if no media arrives
in the first five seconds and allows five seconds of inactivity to drain a
finished broadcast.

An ingest can refuse a reconnect while it still holds the previous session.
To recognize these endpoints across restarts of a destination, each egress
keeps up to 32 keyed fingerprints in memory. It evicts the endpoint whose
last recorded success was longest ago.
Once evicted, a re-added endpoint that immediately refuses the stream is
treated as a first-time refusal. This history holds no stream keys or URLs.

Credentials are stored in `<scene>.destinations.toml` beside the scene file
(`show.destinations.toml` if `--scene` is omitted), or at `--destinations FILE`.
The mixer writes the file atomically with mode `0600` on Unix and refuses any
path inside `--web-dir`. Do not commit or serve this file.

## Recording

Local recording is independent of going live:

```sh
curl -X POST -H "$AUTH" "$BASE/recording/start"
curl -X POST -H "$AUTH" "$BASE/recording/stop"
```

The recorder writes fragmented MP4 (program H.264 video + Opus audio) under
`--recordings` (default `./recordings`). Files are named from the scene file
stem (or `show` without `--scene`) and a UTC timestamp, appending `-2`, `-3`,
and so on on collision or rollover. Changing canvas size or frame rate off air
starts a new segment cleanly. Because fragments are written directly as fMP4,
already-written fragments stay playable if the process is interrupted.

Before the first recording starts, `recording` in state is `null`. After that
it reports `stopping`, `done`, and `files` (`[{ path, finished }]`), where
`path` is the filename and `finished` is:

- `null` while actively writing
- `"saved"` when finalized cleanly
- `"empty"` when no media was written (the empty file is removed)
- `{"failed": "..."}` on error (the partial file is kept)

## Monitoring

`health` in state and WebSocket ticks reports `frame_time_us`, `gpu_copies`,
`encoder_load` (encoded video frames per second), and optional `render_error`.
Use `just render-sw` to exercise compositing, the H.264 encoder smoke test,
egress, and recording on software Vulkan + OpenH264.
