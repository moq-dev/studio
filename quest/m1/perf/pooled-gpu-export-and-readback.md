# [M] Pool GPU export textures, share scaling across MoQ and egress, and cache JPEG readbacks

## Goal

Eliminate per-frame full-canvas `wgpu::Texture` allocations, redundant GPU
copies across MoQ simulcast rungs and `moq-egress` destinations, per-frame
`Scaler` `BindGroup` churn, and per-request thumbnail/preview `Readback`
staging buffer allocations—cutting `gpu_copies` and stabilizing `frame_time_us`
immediately without waiting on upstream `moq-dev/moq#13820`.

Non-goals: single work-carrying `queue.submit()` across `Compositor` +
`Scaler` + `Exporter` or GPU-side Vulkan timeline semaphores (owned by
[single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)
once `moq-dev/moq#13820` lands).

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **Milestone & split:** ✅ place pooled GPU export, shared scaling across MoQ
  and egress, and revision-cached JPEG readbacks in `m1/perf` as an unblocked
  quest alongside `single-submit-export-pipeline.md`, so its gains land before
  `moq-dev/moq#13820` without blocking `m0` (rejected: holding all export
  cleanup behind `moq#13820`; gating `m0`'s final E2E test on `m1` GPU perf).

Implementation steps:

1. **Replace per-frame `device.create_texture` with a pooled texture ring (`rs/moq-studio/src/engine.rs`, `engine/outputs.rs`)**:
   - Today `VideoOutput::send` (`engine.rs:817-868`) allocates a fresh
     full-canvas `wgpu::Texture` and submits a `copy_texture_to_texture` on
     every tick—once for the MoQ program ladder and again for **every**
     distinct `Encode` destination in `engine/outputs.rs`.
   - Replace per-frame allocation with a small fixed-size ring of reusable
     `Arc<wgpu::Texture>` (rebuilt only on canvas resize) and perform at most
     **one** shared copy per changed `program_revision` handed to both the MoQ
     ladder and active `engine/outputs.rs` video workers.
2. **Cache `Scaler` bind groups and deduplicate scaling across MoQ + egress (`rs/moq-scene/src/scale.rs`, `rs/moq-studio/src/engine.rs`, `engine/outputs.rs`)**:
   - Cache `Scaler`'s source `wgpu::BindGroup` keyed by source texture
     identity (rebuilding only when the source texture changes) instead of
     creating a new `BindGroup` on every `Scaler::draw` call.
   - Share scaled textures across MoQ rungs and `moq-egress` destinations that
     request the same `(size, program_revision)` (and prepare `Scaler::encode_into(&mut CommandEncoder, ...)`
     so `single-submit-export-pipeline` can fuse it directly).
3. **Pool `Readback` buffers and cache JPEG bytes by revision (`rs/moq-studio/src/engine/thumbnails.rs`, `rs/moq-studio/src/engine.rs`, `api.rs`)**:
   - Stop calling `moq_video::render::readback::Readback::new(...)` on every
     thumbnail request in `answer_thumbnails()` (`engine/thumbnails.rs:47-55`);
     reuse a bounded pool of `Readback` buffers keyed by `moq_video::Size`.
   - Cache encoded JPEG `Bytes` keyed by `(target, texture_revision)` in a
     shared read-side cache (`Arc<Mutex<...>>` or watch map) so repeated
     `GET /api/v1/preview/frame`, `/scenes/{id}/frame`, and `/sources/{name}/frame`
     requests for unchanged frames perform zero GPU copies and zero JPEG
     re-encodes. For thumbnails, cache hits must atomically refresh that
     thumbnail's `last_asked` timestamp in the shared cache (read by
     `Thumbnails::shown(now)` without an actor command round-trip) so polled
     live thumbnails never expire past `LINGER` (2 s) and freeze while a
     producer is still viewing them.
4. **Verification**:
   - Add tests/benchmarks exercised by `just ci` and `just render-sw`
     verifying:
     - Steady-state ticks with MoQ simulcast + an RTMP destination perform
       zero `device.create_texture` allocations and share one program snapshot
       copy per frame.
     - `Scaler` reuses its cached `BindGroup` across steady-state frames.
     - Repeated preview/thumbnail fetches at an unchanged revision hit the
       JPEG cache without incrementing `gpu_copies`, and polling a live
       thumbnail past `LINGER` (2 s) still refreshes its interest and delivers
       the next frame once its source advances.

Validation: `just ci` and `just render-sw` pass.

## Related

- [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md) - builds single-submit `Exporter` batching on top once `moq-dev/moq#13820` is pinned
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - removes unused `Compositor::outputs` from `rs/moq-scene/src/compositor.rs`
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - reduces steady-state preview JPEG polling in `js/studio`
