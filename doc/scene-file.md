# Scene file

`moq-scene` reads version 1 TOML. A scene file contains no relay URL, API
token, room key, stream key, or WHIP credential. `moq-studio --scene FILE`
loads it before starting the mixer and rejects an invalid file.

## Shape

- `version` must be `1`.
- `[canvas]` requires an even, non-zero `width` and `height`, plus a valid
  `framerate`.
- `[transition]` is optional. Its `kind` is `fade`, `slide`, or `wipe` and its
  duration uses a human-readable string such as `300ms`. `slide` and `wipe`
  also require `direction = "left"`, `"right"`, `"up"`, or `"down"`.
- `[sources.NAME]` defines a source. Supported kinds are `image`, `media`,
  `color`, `broadcast`, `text`, and `scene`.
- `[[scenes]]` lists items back to front. Every item names a source and gives a
  rectangle in canvas pixels. The optional `top` array stays over every scene.
- `[audio.NAME]` sets `heard`, `gain`, `muted`, `pan`, and an optional delay for
  media and broadcast sources.
- `[video.NAME]` sets source-wide crop and filters. An item can add its own
  crop and filters.

Unknown fields are errors. Source paths are relative to the scene file. A
source can be reused in several scenes without opening another feed.

## A simple show

This file uses a color source and a title source. The `items` array is drawn in
the order written.

```toml
version = 1

[canvas]
width = 1920
height = 1080
framerate = 30

[transition]
kind = "slide"
duration = "300ms"
direction = "left"

[sources.backdrop]
kind = "color"
color = "#0b1220"

[sources.lower_third]
kind = "text"
text = "Weekly update"
size = 52
color = "#ffffff"
background = "#2563eb"
padding = 18
radius = 12

[[scenes]]
name = "Main"
items = [
  { source = "backdrop", rect = { x = 0, y = 0, width = 1920, height = 1080 } },
  { source = "lower_third", rect = { x = 80, y = 860, width = 700, height = 100 } },
]
```

## A relay source with audio

Broadcast paths are relative to the relay passed with `--relay`. For example, if `--relay` ends in `/show`, `alice/camera.hang` names a broadcast below that path. A media source
can loop and restart when it is taken. The `video` filter applies everywhere
the source is placed. A scene item can then crop or filter that placement.

```toml
version = 1

[canvas]
width = 1280
height = 720
framerate = 60

[sources.camera]
kind = "broadcast"
path = "alice/camera.hang"

[sources.intro]
kind = "media"
path = "media/intro.mp4"
loop = false
restart = true

[audio.camera]
heard = true
gain = 1.0
pan = 0.0
delay = "80ms"

[video.camera]
filters = [{ kind = "opacity", amount = 0.95 }]

[[scenes]]
name = "Interview"
items = [
  { source = "intro", rect = { x = 0, y = 0, width = 1280, height = 720 } },
  { source = "camera", rect = { x = 720, y = 40, width = 520, height = 640 }, crop = { top = 0.08, bottom = 0.08 } },
]

[[top]]
source = "camera"
rect = { x = 24, y = 24, width = 320, height = 180 }
locked = true
```

`heard` is the program mix setting, but the mixer turns it on automatically
when a source with audio first enters program at startup, Take, or Cut. A
source must also be present in a program scene or on the top layer to be
visible. Set `muted = true` to keep an on-program source silent. Leaving out
`heard` or setting it to false does not keep a newly visible microphone silent.

## Validation

`Collection::from_toml` checks the version, serde shape, references, geometry,
filters, source settings, and scene nesting. The repository test walks
`README.md` and every Markdown file under `doc/`, parsing each fenced
`toml` scene example with the same loader. A non-scene TOML snippet must be
marked `toml,ignore`.
