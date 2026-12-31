# [M] Harden moq-scene compositor caching, invalidation, and effects math

## Goal

Fix verified GPU cache-thrashing, sentinel-texture, TOCTOU, float-overflow,
and empty-submit bugs in `rs/moq-scene`'s compositor and effects pipeline
(`compositor.rs`, `effect.rs`, `scale.rs`, `collection.rs`, and `source.rs`'s
`Slot` and dead `Sources::restart()`), simplify `Compositor`'s fragmented
invalidation counters, and add targeted regression tests for every defect.

Non-goals: single-submit fused compositor + downscale + batched `Exporter`
pipeline (tracked in
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)),
media playback / broadcast stall fixes (tracked in
[scene-playback-and-media-hardening](/quest/m0/scene-playback-and-media-hardening.md)),
or broad new `klaw` / `proptest` suites (sequenced into `m1` in
[scene-and-engine-klaw-proptest-proofs](/quest/m1/scene-and-engine-klaw-proptest-proofs.md)
per the settled `m0`/`m1` split).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): fix the dense
cluster of compositor invalidation, `Effects` multi-target pool GC,
`Slot::clear()`, and `Area`/uniform overflow bugs together with a clean
per-target dirty model and targeted regression tests in `m0`, while keeping
new `klaw` models and `Effects` `proptest` expansion in `m1` (rejected:
patching individual counters while leaving the 6-counter invalidation dance
intact; deferring multi-target `prepared_cache` eviction to `m1`).

### Verified defects to fix

1. **`prepared_cache` evicts static filtered overlays every 30 ticks in multi-target frames (`rs/moq-scene/src/effect.rs:711, 970-984, 1029-1038`)**:
   - `Effects::frame()` resets `raster.used = false`, and `Cached::get()`
     upgrades a weak `Lease` without setting `raster.used = true`. While
     `frame.leases` survives until the end of `Effects::submit()` for the
     *last* target in a frame, `Frame::target()` (`effect.rs:711`) executes
     `self.leases.clear()` whenever a subsequent target starts.
   - Any static filtered overlay drawn into an earlier target (a nested scene,
     or `program` whenever `off_air` or any thumbnail draws after `program` in
     the same tick) loses its `Lease` before `self.pool.retain_mut` checks
     `Arc::strong_count(&raster.lease) > 1`, so its raster ages out and gets
     destroyed, reallocated, and re-blurred every `RASTER_IDLE_FRAMES`
     (30 ticks = 0.5 s at 60 fps).
   - Track used pooled rasters across the whole `Frame` (e.g., mark
     `raster.used = true` when `Effects::draw` samples a pooled raster, or keep
     a frame-wide used set untouched by `Frame::target()`) so cached rasters in
     every target live while drawn and evict cleanly after `RASTER_IDLE_FRAMES`
     unused ticks.
2. **`Slot::clear()` 1x1 dummy texture sentinel (`rs/moq-scene/src/source.rs:64-72, 144-149`, `rs/moq-scene/src/compositor.rs:490-493, 774-782, 945-978`)**:
   - `Slot::clear()` writes a fake 1x1 `[0,0,0,0]` `Picture::Rgba` that
     `Compositor::update()` immediately uploads right after clearing
     `layer.picture = None`, causing `Feed::picture_size()` and
     `Compositor::picture_size()` to report `Some((1, 1))`,
     `Compositor::thumbnail()` to return a blank 2x2 texture instead of `None`,
     and bordered shapes to draw an empty border box.
   - Make `Slot` represent cleared state explicitly (`Taken { picture: Option<Picture>, cleared: bool }`)
     so cleared sources hold `layer.picture = None` and upload no dummy
     texture.
3. **Delete dead `Sources::restart()` (`rs/moq-scene/src/source.rs:601-605`)**:
   - `Sources::restart()` has zero callers in the repository (media restarts
     use play cues, and `Sources::stop()` is only called in
     `shutdown_lifecycle`), and calling it would leave a stale `Layer` in
     `Compositor`. Delete the unused method cleanly per pre-1.0 pruning rules.
4. **TOCTOU blank thumbnails & oversized-texture panic (`rs/moq-scene/src/compositor.rs:703, 945-978`)**:
   - `thumbnail_targets()` peeks `sources.get(source).and_then(|f| f.picture_size())`
     after `update()` already drained the mailbox. A picture arriving between
     the two calls allocates a blank target stamped with the current
     `draw_gen` (or panics `device.create_texture` if dimensions exceed
     `max_texture_dimension_2d`).
   - Read strictly from `self.layers` inside `thumbnail_targets()` and enforce
     `device.limits().max_texture_dimension_2d`.
5. **`f32` overflow to `±inf` / `NaN` in `Area` and GPU draw uniforms (`rs/moq-scene/src/collection.rs:1428-1434, 1572-1579`, `rs/moq-scene/src/effect.rs:344-402, 1076-1145`)**:
   - `Rect::new` and `Filter::drop_shadow` accept arbitrary finite `f32`s whose
     sums/differences overflow to `±inf`, producing `inf / inf = NaN` in
     `Uniform.rect`/`input`/`item` and `margins`.
   - Bound/sanitize coordinate and shadow math (or reject extreme coordinates
     in `Rect`/`DropShadow` and use `f64` intermediates in `Area`/margins) so
     every emitted `Uniform` field is guaranteed finite for all valid inputs.
6. **`nested_targets` thrashing, transition thumbnail redraws, empty submits, and `Scaler::encode_into` safety**:
   - `rs/moq-scene/src/compositor.rs:782-795, 1164-1166, 1303-1320`: stop
     dropping off-air nested scene textures on ticks where rate-limited
     thumbnails are not due (`std::mem::take` pool thrashing), and promote
     clean non-program thumbnails in `mark_clean_targets()` during transitions.
   - `rs/moq-scene/src/effect.rs:977-1028`, `compositor.rs:733-734`: skip
     `create_command_encoder` and `queue.submit` on clean ticks with zero
     passes.
   - `rs/moq-scene/src/scale.rs:393-441`: validate `rect` bounds in
     `Scaler::encode_into` (`width > 0 && height > 0 && x + width <= out_w && y + height <= out_h`)
     and do not poison `self.last` if the caller drops the encoder unsubmitted.
   - Simplify `Compositor`'s 6 overlapping version/generation counters into
     explicit per-target dirty/epoch tracking.

### Verification

- Targeted regression tests:
  - Multi-target static-overlay cache test (drawing another target such as
    `off_air` or a thumbnail *after* the target holding the blurred overlay for
    > `RASTER_IDLE_FRAMES`, e.g. 40 ticks) asserting zero raster reallocations
    and failing on unfixed code.
  - `Slot::clear()` tests asserting `Feed::picture_size() == None`,
    `Compositor::picture_size() == None`, `Compositor::thumbnail() == None`,
    and no border box drawn for cleared sources.
  - Extreme-coordinate `Rect`/`DropShadow` uniform finiteness tests, clean-tick
    zero-submit test, `nested_targets` survival across non-thumbnail ticks, and
    `Scaler::encode_into` bounds + unsubmitted-encoder cache tests.

Validation: `just ci` passes cleanly (including `render-sw` on Linux).

## Related

- [Harden moq-scene media playback, broadcast stalls, and edit history invariants](/quest/m0/scene-playback-and-media-hardening.md) - sibling `moq-scene` quest covering `Driver::media`, `Driver::broadcast`, `media.rs`, and `edit.rs`
- [Add klaw state-machine models and proptest suites for moq-scene and engine](/quest/m1/scene-and-engine-klaw-proptest-proofs.md) - `m1` exhaustive `klaw` model for `Compositor` + `Effects` and `Effects::prepare` `proptest`
- [Single-submit fused compositor, downscale, and simulcast export pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - builds on `Compositor` and `Scaler::encode_into`
