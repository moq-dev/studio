# [S] Replace raw Scaler textures and Mixer audio-bus arguments with typed handles

## Goal

Eliminate `wgpu` panics and silent stale-frame bugs in `moq_scene::Scaler`,
eliminate silent bus-freeze and sample-rate drift bugs in
`moq_scene::source::Mixer`, eliminate mismatched-bus and non-stereo panics in
`moq_scene::source::Sources`, and make dropped `source::Driver`s fail loud
instead of leaving feeds stuck in `Status::Starting`.

Non-goals: pooling GPU export textures across ticks or fusing `Compositor` +
`Scaler` + `Exporter` into one `queue.submit()` (owned by
[pooled-gpu-export-and-readback](/quest/m1/perf/pooled-gpu-export-and-readback.md)
and
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)),
or changing `moq-audio`'s bus API upstream.

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **`Scaler` prose contract & wgpu panics**:
  `rs/moq-scene/src/scale.rs:8-13, 91, 183-210` accepts a raw
  `(&wgpu::Texture, u64)` on `Scaler::scale` and `Scaler::fit`. Callers must
  remember to create `source` with `FORMAT`, `TEXTURE_BINDING`, and
  `moq_scene::view_formats(&device)` (otherwise `scale_view` panics inside
  `wgpu`) and must manually bump `revision: u64` whenever pixels change
  (otherwise `Scaler` silently returns stale pixels). `Scaler::new` also
  panics inside `wgpu` if `size` is zero or exceeds `max_texture_dimension_2d`.
  `rs/moq-studio/src/engine.rs:823-838` (`VideoOutput::send`) manually
  duplicates that `TextureDescriptor` + `view_formats` setup.
- **Unbound `rate` and separate `bus`/`mixed` in `source`**:
  `rs/moq-scene/src/source.rs:265-287` (`Mixer::advance_to(&mut self, elapsed: Duration, rate: u32)`)
  takes a caller-supplied `rate: u32`—a wrong rate silently drifts A/V sync,
  and `rate == 0` computes `samples(...) == 0` so the bus silently never
  advances at all. `source::Context` (`source.rs:212-226`) takes `pub bus: Bus`
  and `pub mixed: Mixed` as separate fields, allowing mismatched buses to be
  paired. `Sources::sync` (`source.rs:413`) panics with
  `.expect("stereo bus pans")` if the caller built a non-stereo `Bus`.
- **Silent `Status::Starting` hang on dropped `Driver`**:
  `Sources::sync` (`source.rs:377`) returns `Vec<Driver>` without
  `#[must_use]`, and dropping a `Driver` without calling `.run()` or `.fail()`
  leaves its `Feed::status()` permanently at `Status::Starting`.

Decided 2026-12-28 (afk, /quest-afk):

- **Typed `FrameRef<'a>` / `FrameTexture` & fallible `Scaler::new` (breaking):**
  ✅ introduce `FrameRef<'a>` (returned by `Compositor::program_frame(&self)`
  and `FrameTexture::as_ref(&self)`, exposing `.texture()` and `.revision()`)
  and `FrameTexture` (`FrameTexture::new(device, size) -> Result<Self, Error>`,
  allocating `FORMAT` with `view_formats(device)` and
  `COPY_SRC | COPY_DST | TEXTURE_BINDING`, populated via
  `copy_from(&mut self, encoder, src: FrameRef<'_>)`), change `Scaler::new` to
  return `Result<Self, Error>`, change `Scaler::scale` / `Scaler::fit` to take
  `FrameRef<'_>`, and demote `moq_scene::view_formats` to `pub(crate)`
  (rejected: keeping raw `(&wgpu::Texture, u64)` on `Scaler` with doc warnings;
  runtime-validating `wgpu::Texture` format on every draw, which still cannot
  inspect `view_formats` or enforce matching `revision`).
- **Coupled `source::AudioBus` & rate-owning `Mixer` (breaking):** ✅ introduce
  `source::AudioBus` created exclusively via
  `source::AudioBus::new(config: moq_audio::bus::Config, start: Instant) -> Result<(Mixer, AudioBus), Error>`
  that validates `config.layout == moq_audio::Layout::Stereo` at setup
  (removing the runtime panic in `Sources::sync`), stores `sample_rate` inside
  `Mixer` once so `Mixer::advance_to(&mut self, elapsed: Duration)` drops its
  `rate: u32` argument completely, and replaces `source::Context`'s separate
  `bus` + `mixed` fields with `audio: AudioBus` (with read-only `bus()` and
  `mixed()` getters) (rejected: returning `Result` on every 10 ms `advance_to`
  tick; keeping separate `bus` and `mixed` fields on `Context`).
- **`#[must_use]` `Driver` with fail-on-drop:** ✅ mark `Driver` and
  `Sources::sync` `#[must_use]`, and in `Driver::drop` transition any feed
  still in `Status::Starting` (whose `Feed` is still alive) to
  `Status::Failed("source driver dropped before starting")` without altering
  `Feed::strip()` so direct-strip unit tests (e.g., `rs/moq-studio/src/feed.rs:362`)
  keep working cleanly (rejected: silently leaving dropped drivers in
  `Status::Starting` forever).

Implementation steps:

1. **Add `FrameRef<'a>` / `FrameTexture` and harden `Scaler` (`rs/moq-scene/src/scale.rs`, `compositor.rs`, `lib.rs`)**:
   - Define `FrameRef<'a>` (holding `&'a wgpu::Texture` and `u64` revision,
     constructible only inside `moq-scene`, with `texture(&self) -> &'a wgpu::Texture`
     and `revision(&self) -> u64`) and `FrameTexture` (owning a `FORMAT`
     texture allocated with `view_formats(device)` and `COPY_SRC | COPY_DST | TEXTURE_BINDING`,
     plus its copied `revision: u64`, validated against non-zero dimensions and
     `device.limits().max_texture_dimension_2d`).
   - Add `FrameTexture::new(device, size) -> Result<Self, Error>`,
     `FrameTexture::copy_from(&mut self, encoder: &mut wgpu::CommandEncoder, src: FrameRef<'_>) -> Result<(), Error>`
     (validating matching dimensions and copying both pixels and `revision`),
     and `FrameTexture::as_ref(&self) -> FrameRef<'_>`.
   - Add `Compositor::program_frame(&self) -> FrameRef<'_>` (keeping or
     replacing `program()`/`program_revision()` cleanly—prefer replacing raw
     pairs with `program(&self) -> FrameRef<'_>` so callers cannot mismatch a
     texture with the wrong revision).
   - Change `Scaler::new(device, queue, size) -> Result<Self, Error>` (checking
     non-zero dimensions and GPU `max_texture_dimension_2d`), change
     `Scaler::scale(&mut self, source: FrameRef<'_>)` and
     `Scaler::fit(&mut self, source: FrameRef<'_>)`, and remove `view_formats`
     from `rs/moq-scene/src/lib.rs` re-exports.
   - Update `rs/moq-studio/src/engine.rs` (`VideoOutput::send`, `VideoInput`,
     `Program::frame`) and `engine/outputs.rs` to pass `FrameRef` /
     `FrameTexture` instead of manual `TextureDescriptor` + `view_formats` +
     separate `revision: u64`.
2. **Add `source::AudioBus`, remove `rate` from `Mixer::advance_to`, and harden `Driver` (`rs/moq-scene/src/source.rs`, `playout.rs`, `rs/moq-studio/src/engine.rs`, `feed.rs`)**:
   - Introduce `source::AudioBus` and
     `AudioBus::new(config: moq_audio::bus::Config, start: Instant) -> Result<(Mixer, AudioBus), Error>`
     (validating stereo layout up front, rejecting `sample_rate == 0`, and
     capturing `sample_rate` in `Mixer`). Remove `Mixer::new` (or keep it
     `pub(crate)`).
   - Change `Mixer::advance_to(&mut self, elapsed: Duration)` to use
     `self.sample_rate`, removing the redundant `rate: u32` parameter and
     updating `Program` (`rs/moq-studio/src/engine.rs`) to drop `bus_rate`
     from `advance_to`.
   - Replace `source::Context`'s `bus` and `mixed` fields with
     `pub audio: AudioBus` (with `audio.bus()`, `audio.mixed()`, and
     `audio.config()` accessors).
   - Add `#[must_use]` on `source::Driver` and `Sources::sync`, add a `Drop`
     impl on `Driver` that sets `Status::Failed(...)` if its feed is still
     `Status::Starting` and still observed (skipping when `run()` or `fail()`
     already ran).
3. **Tests**:
   - Add tests verifying `Scaler::new` rejects zero and oversized dimensions,
     `FrameTexture::copy_from` rejects mismatched dimensions and propagates
     revisions to `Scaler`, `AudioBus::new` rejects mono/unsupported layouts at
     setup instead of panicking in `Sources::sync`, `Mixer::advance_to` works
     without a caller-supplied rate, and dropping a `Driver` transitions its
     `Feed` out of `Status::Starting` into `Status::Failed`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [pooled-gpu-export-and-readback](/quest/m1/perf/pooled-gpu-export-and-readback.md) - pools `FrameTexture`s in `VideoOutput::send` instead of allocating raw `wgpu::Texture`s per frame
- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - `Scaler::encode_into` takes `FrameRef<'_>` instead of `(&wgpu::Texture, u64)`
