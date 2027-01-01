# Scene file

`moq-scene` reads version 1 TOML. Scene files contain no relay URLs, API
tokens, room keys, stream keys, or WHIP credentials, so they are safe to commit
and share. `moq-studio --scene FILE` validates the file at startup and rejects
unknown fields, invalid references, invalid geometry, unsupported versions, and
scene nesting cycles.

## Editing in Rust

`Collection::from_toml` checks the file version and validates the graph.
Direct Serde deserialization also checks the graph. The same rules apply
when editing a collection in memory.

```rust
use moq_scene::{Collection, Error, Scene};

fn add_scene(show: &mut Collection) -> Result<(), Error> {
    let mut draft = show.draft("Add closing scene");
    draft.insert_scene(show.scenes().len(), Scene::new("Closing"))?;
    show.apply(&draft.finish()?)
}
```

An edit may temporarily break a reference while moving items or renaming
scenes. `draft.collection()?` returns an owned snapshot only when the current
graph is valid. `draft.into_parts()?` returns the validated collection and
its undoable edit together. A failed `apply` leaves the show unchanged.

Cloning preserves the in-memory version. Visual edits produce fresh visual
versions, while audio-only edits keep the visual version so cached frames and
prepared effects remain usable. No-op edits preserve both stamps. These stamps
stay out of the file. `Compositor::render` uses the visual stamp to invalidate
cached frames and drop deleted scenes from program, off air, and active
transitions. Call `Compositor::retain` if you need to query those selections
before rendering.

## Running a collection in Rust

After rendering, borrow the program with `compositor.program_frame()`. Pass
this `FrameRef` to `Scaler::scale`, `fit`, or `encode_into`. Use `texture()` for
readback and `revision()` to track changes on that compositor. To hold a frame
across renders, allocate a matching `FrameTexture`, record
`snapshot.copy_from(&mut encoder, frame)?`, then submit the encoder before
rendering again. Scale the saved frame with `scaler.scale(snapshot.frame())`.

`source::AudioBus::new(config, start)?` returns a `(Mixer, AudioBus)` pair.
Set `Context::audio` to that bus and advance the mixer with the current absolute
`Instant`. It uses the configured sample rate. Setup rejects zero rates and
non-stereo layouts because source strips support stereo panning.
For each driver returned by `Sources::sync` or `sync_routed`, schedule
`driver.run()` or call `driver.fail(reason)`. Dropping a driver while its feed
is starting sets the feed to `Status::Failed`. Keep the drivers, mixer clock
and audio encoders off the synchronous render thread. Studio runs them on
the caller's Tokio runtime, which must stay active until the engine stops.

## Top-level schema

| Key | Required | Description |
| --- | --- | --- |
| `version` | Yes | Must be `1` |
| `[canvas]` | Yes | Even non-zero `width` and `height` (pixels), plus valid `framerate` (fps) |
| `[transition]` | No | Omitting `[transition]` gives a `300ms` fade. When present, `kind` (`"fade"`, `"slide"`, or `"wipe"`) and `duration` are both required, with a maximum duration of `60s`; `slide` and `wipe` also require `direction` (`"left"`, `"right"`, `"up"`, or `"down"`) |
| `[sources.NAME]` | No | Named sources (reusable across multiple scenes without reopening feeds). Names must be non-blank and contain no control characters |
| `[audio.NAME]` | No | Program audio settings for `media` and `broadcast` sources |
| `[[scenes]]` | No | Ordered scenes (`name`, `items` drawn back to front) |
| `[[top]]` | No | Always-on-top items drawn over every scene (unaffected by transitions) |

Colors use `#rrggbb` or `#rrggbbaa` (straight-alpha sRGB). Image and media paths
are relative asset names. They may contain nested directories and `./`, but
must not be absolute or contain `..` segments, URL schemes (`://`), Windows
drive prefixes, or control characters. At runtime they resolve under
`--media-dir`, which defaults to the scene file's directory.

## Sources

| `kind` | Fields | Notes |
| --- | --- | --- |
| `image` | `path` | PNG or JPEG still |
| `media` | `path`, `loop` (default `false`), `restart` (default `false`) | MP4, M4V, MOV, MKV, WebM, TS, or FLV; `restart` replays from start when taken on air, and a looping file of a single moment holds its picture |
| `color` | `color` | Solid `#rrggbb` or `#rrggbbaa` fill |
| `broadcast` | `path` | Non-empty broadcast path relative to `--relay`, with no URL scheme, query or fragment, dot segments, or control characters |
| `text` | `text`, `size` (default `48`), `color` (default `#ffffff`), `background`, `padding` (default `0`), `radius` (default `0`) | Bundled Noto Sans SemiBold (Latin, Greek, Cyrillic); max `4096` px per side and `4096` NFC glyphs |
| `scene` | `scene` | Nested scene rendered as a picture; cycles are rejected |

## Items

Each entry in `scenes[].items` or `[[top]]` places a source on the canvas:

| Field | Default | Description |
| --- | --- | --- |
| `source` | required | Name of a defined `[sources.NAME]` entry |
| `rect` | required | `{ x, y, width, height }` in canvas pixels (non-negative width/height) |
| `visible` | `true` | Hidden items keep their position in the stack |
| `locked` | `false` | Pointer passes through in the producer UI |
| `shape` | square, no border | `{ corners = [tl, tr, br, bl], border, color }`; each corner is `0.0..=0.5` of the shorter side, `border` is in canvas pixels |
| `crop` | none | `{ left, top, right, bottom }` fractions in `0.0..1.0` (`left + right < 1`, `top + bottom < 1`) |
| `filters` | `[]` | Array of filters applied in listed order |

## Filters

Filters are configured per item and run in listed order:

| `kind` | Fields | Range / units |
| --- | --- | --- |
| `opacity` | `amount` | `0.0..=1.0` |
| `brightness` | `amount` | `>= 0.0` (`1.0` = unchanged) |
| `contrast` | `amount` | `>= 0.0` (`1.0` = unchanged) |
| `saturate` | `amount` | `>= 0.0` (`1.0` = unchanged) |
| `grayscale` | `amount` | `0.0..=1.0` |
| `sepia` | `amount` | `0.0..=1.0` |
| `invert` | `amount` | `0.0..=1.0` |
| `hue_rotate` | `degrees` | Finite angle in degrees |
| `blur` | `radius` | `>= 0.0` (standard deviation in canvas pixels) |
| `drop_shadow` | `x`, `y`, `blur`, `color` | Offset and blur (`>= 0.0`) in canvas pixels, plus `#rrggbb[aa]` |
| `chroma_key` | `color`, `similarity`, `smoothness`, `spill` | `#rrggbb[aa]` key color; `similarity`, `smoothness`, `spill` in `0.0..=1.0` |

## Audio

`[audio.NAME]` is valid only for `media` and `broadcast` sources:

| Field | Default | Range |
| --- | --- | --- |
| `heard` | `false` | Include in program mix unless muted |
| `gain` | `1.0` | Linear gain `>= 0.0` (`1.0` = unity) |
| `muted` | `false` | Keep silent even when entering program |
| `pan` | `0.0` | `-1.0` (left) to `1.0` (right) |
| `delay` | `"0s"` | Duration string up to `"2s"` |

A source with `heard = true` enters the program mix unless muted. At startup,
on Take or Cut, and when an edit makes a source visible on program, the mixer
also routes it for the current run. These automatic routes survive later cuts
and gain edits without changing the saved show. Undo and Redo restore the
routes changed by the corresponding edit. Set `muted = true` to keep a source
silent even when it appears on program again.

## Examples

### Simple show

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

### Relay broadcast, media, filters, and top layer

Broadcast paths are relative to `--relay` (with `--relay https://relay.example.com/show`,
`path = "alice/camera.hang"` reads `show/alice/camera.hang`).

```toml
version = 1

[canvas]
width = 1280
height = 720
framerate = 60

[sources.camera]
kind = "broadcast"
path = "alice/camera.hang"

[sources.logo]
kind = "image"
path = "assets/logo.png"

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

[[scenes]]
name = "Interview"
items = [
  { source = "intro", rect = { x = 0, y = 0, width = 1280, height = 720 } },
  { source = "camera", rect = { x = 720, y = 40, width = 520, height = 640 }, crop = { top = 0.08, bottom = 0.08 }, shape = { corners = [0.05, 0.05, 0.05, 0.05] } },
]

[[top]]
source = "logo"
rect = { x = 24, y = 24, width = 160, height = 64 }
locked = true
```

## Validation test

`rs/moq-scene/tests/docs.rs` walks `README.md` and every Markdown file under
`doc/` and parses every fenced `toml` block with `Collection::from_toml` and
`Collection::validate`. Mark any non-scene TOML snippet with ```` ```toml,ignore ````.
