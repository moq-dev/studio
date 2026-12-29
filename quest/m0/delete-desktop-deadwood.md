# [M] Delete post-pivot desktop deadwood, Collection::video, and refresh VISION.md

## Goal

Remove ~3,000+ lines of unreferenced desktop-era modules and seams left behind
after the headless pivot, remove the crate-wide `#![expect(dead_code)]`
suppression in `rs/moq-studio/src/main.rs`, drop uneditable `Collection::video`
from `show.toml`, eliminate redundant mix-minus rebuilds in `Feeds::sync`, and
update `VISION.md` to match the headless GPU mixer + web studio direction.

Non-goals: adding new `/api/v1/probe` diagnostic endpoints (probe/uplink are
deleted rather than re-exposed), changing the remaining `show.toml` fields, or
refactoring `Program` lifecycle internals (covered by
[live-controller-state-machine](/quest/m0/live-controller-state-machine.md)).

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **Scope of cut:** ✅ delete all unwired desktop modules (`health.rs`,
  `probe.rs`, `uplink.rs`, `clip.rs`, `file.rs`) and unused `moq-scene` seams
  (`Compositor::outputs`, `Sources::solo`, `ladder::Joins`), keep a minimal
  `render-sw` software-encoder smoke test, and drop uneditable
  `Collection::video` from `show.toml` (rejected: keeping `Collection::video`
  and exposing API routes for it; keeping `probe.rs` and `uplink.rs` wired as
  `/api/v1/probe` diagnostics).

Concrete deletions and cleanups:

1. **Delete unwired `rs/moq-studio` desktop modules and drop `#![expect(dead_code)]`**:
   - Delete `rs/moq-studio/src/health.rs`, `rs/moq-studio/src/health/test.rs`,
     `rs/moq-studio/src/probe.rs`, and `rs/moq-studio/src/uplink.rs`.
   - Move a minimal software H.264 encode smoke test into `engine::tests` (or a
     dedicated ignored test in `rs/moq-studio`) and update `render_sw_studio`
     in `justfile` so `just render-sw` still exercises software Vulkan +
     OpenH264 encoding without keeping 509 lines of `probe.rs`.
   - Delete unused `Joins`, `priority`, and `REFRESH` (if unreferenced) from
     `rs/moq-studio/src/ladder.rs`.
   - Replace the hand-rolled `Args::parse` in `rs/moq-studio/src/main.rs` with
     `usage_rs` (already a workspace dependency used by `guests::Config`).
   - Remove `#![expect(dead_code, ...)]` from `rs/moq-studio/src/main.rs` and
     delete any remaining dead fields/helpers surfaced by `cargo clippy` (such
     as write-only `video_finished` / `audio_finished` if unawaited).
2. **Delete unused `rs/moq-scene` desktop seams and drop `Collection::video`**:
   - Delete `rs/moq-scene/src/clip.rs` (desktop clipboard TOML) and
     `rs/moq-scene/src/file.rs` (desktop drag-and-drop file probe) and remove
     their re-exports from `rs/moq-scene/src/lib.rs`. Note: update
     [video-rotation](/quest/m0/media-quality/video-rotation.md) to drop its
     `file::picture` step when `file.rs` is removed.
   - Remove `outputs: BTreeMap<SceneId, Output>`, `Output`, `set_outputs`,
     `output`, `live`, and `Shows::Output` from `rs/moq-scene/src/compositor.rs`
     (zero callers outside `moq-scene` unit tests).
   - Remove `solo: BTreeMap<String, Mix>`, `solo`, and `soloed` from
     `rs/moq-scene/src/source.rs` (zero callers outside `moq-scene` unit tests).
   - Remove `Collection::video`, `Video`, `Change::Video`, `Draft::set_video`,
     and `ApiCollection::video` (per-item `crop` and `filters` remain). Update
     `doc/scene-file.md`, `doc/api.md`, and scene-file doc tests.
3. **Avoid redundant mix-minus rebuilds in `Feeds::sync`**:
   - In `rs/moq-studio/src/feed.rs`, track each guest's current excluded voice
     strip set (or identity/source list) and only call `pick.set(program.minus(voices))`
     when that set actually changes, instead of allocating a new `Minus` and
     `Reader` and triggering a mix switch on every unrelated scene edit.
4. **Refresh `VISION.md`**:
   - Rewrite `VISION.md` to align with the headless GPU mixer (`rs/moq-studio`,
     `rs/moq-scene`, `rs/moq-egress`), thin web studio (`js/studio`), OBS/CLI
     ingest, and future client-rendered stages (`#591`), removing retired
     desktop-only claims (`egui`, CEF, virtual cameras, global hotkeys).

Validation: `just ci` and `just render-sw` pass with zero `dead_code` crate
suppressions in `rs/moq-studio`.

## Related

- [m0](/quest/m0/README.md) - completes the post-pivot dead-code cleanup before headless `m0` ships
- [video-rotation](/quest/m0/media-quality/video-rotation.md) - references `file::picture`, which goes away with `rs/moq-scene/src/file.rs`
- [pooled-gpu-export-and-readback](/quest/m1/perf/pooled-gpu-export-and-readback.md) - benefits from removing `Compositor::outputs` before export batching
