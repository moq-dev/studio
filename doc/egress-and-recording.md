# Egress and recording

The mixer can publish a program to a MoQ relay, one or more legacy ingest
servers, and a local fragmented MP4 recorder. These consumers share the
program compositor and its clock.

## Destinations

Add destinations through the control API. RTMP and RTMPS URLs end at one app
path and receive the stream key separately. WHIP uses the full HTTP(S) ingest
URL and always uses Opus audio.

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

The default video settings are H.264, 1080 lines, up to 60 frames per second,
6,000 kb/s, a two-second keyframe interval, and constant bitrate. Settings are
validated before a destination is saved. Destinations with identical video
settings share one encoder. An RTMP or RTMPS destination can request AAC. MoQ,
WHIP, and recordings use Opus.

`GET /api/v1/state` and WebSocket updates include each destination's opaque
`id`, `name`, `kind`, enabled state, audio and video settings, connection state,
and a safe error. RTMP app URLs are visible. Stream keys and full WHIP URLs are
kept in the private destinations file.

The default file is next to the scene, such as `show.destinations.toml` for
`show.toml`. Use `--destinations FILE` to choose another location. The mixer
writes it atomically with mode `0600` on Unix and refuses a path inside
`--web-dir`. Do not commit or serve this file.

## Recording

Recording is independent of live destinations.

```sh
curl -X POST -H "$AUTH" "$BASE/recording/start"
curl -X POST -H "$AUTH" "$BASE/recording/stop"
```

The recorder writes a fragmented MP4 containing the program's H.264 video and
Opus audio under `--recordings`, which defaults to `./recordings`. The first
file uses the scene stem and a UTC timestamp. If a file already exists, `-2`,
`-3`, and so on are used. A canvas size or frame-rate change off air starts a
new segment. Completed fragments remain playable after an interrupted write.

The state `recording` object reports `stopping`, `done`, and each file's
`finished` value. A saved file is `saved`. An empty file is removed. A failed
write keeps the partial file and reports `failed` with an error.

## Monitoring

The state `health` object contains `frame_time_us`, `gpu_copies`, and
`encoder_load`. Use these measurements when choosing a canvas, output ladder,
or hardware encoder. `just render-sw` exercises the compositor, H.264 probe,
egress, and recorder with software Vulkan and OpenH264.
