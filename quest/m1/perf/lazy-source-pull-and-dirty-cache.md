# [L] Visibility-first source pull, cross-frame dirty caching, and zero-copy portrait resolution

## Goal

`moq-scene` pulls and uploads GPU frames only for sources visible in a drawn
target (`program`, `portrait`, `preview`, or due thumbnails), caches `Picture`
bind groups by texture identity, tracks per-source and per-scene generation
counters to skip redundant effect passes and clean target re-renders across
ticks, resolves `Format::Portrait` placement zero-copy without cloning
`Collection` at 120 Hz, and allocates transition/preview targets lazily from a
transient pool. `moq-scene` stays strictly UI-free.

## Plan

Today:
- `Compositor::update` (`rs/moq-scene/src/compositor.rs:1328-1389`) pulls and
  GPU-renders *every* source in `collection.sources` before visibility is
  computed, wasting decoder, DMA-BUF import, and GPU render work on off-air
  scenes.
- `Layer::develop` (`compositor.rs:456`) calls `effects.picture(raw)` on every
  fresh frame, creating a brand-new `TextureView` + `BindGroup` even when the
  underlying `wgpu::Texture` object did not change.
- `Compositor::render` (`compositor.rs:1117`) calls
  `collection.formatted(Format::Portrait)` (`rs/moq-scene/src/format.rs:264`),
  deep-cloning the entire `Collection` (scenes, items, filter vecs, strings,
  maps) on every 120 Hz tick whenever Both formats is enabled.
- `Draw::prepared` (`compositor.rs:2565`) dies at the end of every tick, so
  30/60 fps cameras and static blurred/shadowed overlays re-run their full
  multi-pass effect pipeline and full-canvas composite 120 times/sec.
- `Program::new` (`compositor.rs:236`) and `View::new` (`compositor.rs:150`)
  keep `incoming`, `outgoing`, and `preview` full-canvas textures permanently
  resident in VRAM (66–265 MB across both formats) even when idle.

Implementation:
- **Visibility-first lazy pull**: Compute the active source set (`program`,
  active transition `from`, `preview` when editing off air, and due
  thumbnails, traversing nested `Source::Scene` items) *before*
  `Compositor::update`. While a source is off air, skip calling `feed.take()`
  — leaving any unread picture in its mailbox (`Slot::show` already replaces
  undrawn frames without piling up, while preserving the single picture of
  `Source::Color`, `Source::Image`, and quiet browser pages plus any `cleared`
  flag until the source becomes visible). Keep off-air sources decoding and
  delivering frames into their mailbox normally so `Feed::stalled`
  (`source.rs:868-879`) stays accurate and cutting to an off-air scene shows a
  current frame immediately without waiting on a keyframe; skip only GPU
  import, upload, and render while off air. Cache each `Layer`'s `Picture`
  bind group by `wgpu::Texture` identity (`global_id` / pointer / generation)
  so reused textures allocate zero bind groups per frame.
- **Zero-copy `Format::Portrait`**: Delete `Collection::formatted`'s per-tick
  full clone in `Compositor::render`. Pass `Format` into `Draw` and resolve
  `collection.portrayed(item, format)` zero-copy during draw traversal.
- **Cross-frame generation caching**: Maintain a monotonic `content_gen: u64`
  per `Layer` (incremented only on a new frame or clear) and a `layout_gen` on
  `Collection` / scene edits. Cache expensive multi-pass `Prepared` rasters
  and nested `Source::Scene` targets across ticks by
  `(item_id, layout_gen, source_gen, target_size)` (evicting stale entries
  automatically), and skip executing an entire target render pass (`program`,
  `portrait`, `preview`, or thumbnail) when its dependency tuple matches the
  last drawn generation — signaling unchanged outputs so encoders/UI reuse the
  existing texture cleanly.
- **Lazy transition & preview targets**: Allocate `incoming`, `outgoing`, and
  `preview` targets on demand from the transient pool only during active
  transitions or off-air editing, releasing them back when idle.
- **Verification**: Add unit tests in `moq-scene` verifying (a) off-air
  sources perform zero GPU renders/uploads, (b) static/unchanged frames execute
  zero effect and target render passes on subsequent ticks, (c) Both formats
  renders without cloning `Collection`, and (d) idle `Compositor` holds zero
  `incoming`/`outgoing`/`preview` textures.

## Required

- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - removes published-scene render targets from `compositor.rs`
- [Trim visual FX, keyframes, advanced transitions, clones, and program sources](/quest/m0/prune/trim-scene-fx.md) - removes keyframes, clones, program sources, and advanced transitions from `compositor.rs`
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - removes `matte` and `dark` passes from `compositor.rs`
- [Replace Blitz/Vello HTML overlays with a simple native text layer](/quest/m0/prune/drop-blitz-overlays.md) - removes Blitz overlay worker hooks from `compositor.rs`
- [Delete Keep out of the way, Slots, Roles, and Auto-reflow](/quest/m0/prune/drop-smart-layout.md) - removes `reflow` and `place` `Cow<Collection>` portrait staging from `compositor.rs` so `Format::Portrait` can resolve zero-copy without cloning `Collection`

## Related

- [Direct planar compositing and shared GPU completion](/quest/m1/perf/direct-planar-compositing.md) - builds directly on visibility-first pull to sample planar frames with zero intermediate RGBA pass
- [Effects raster pool, physical thumbnail scaling, R8 shadows, and fast-path shading](/quest/m0/perf/effects-pool-and-shadows.md) - shares the transient raster/target pool
