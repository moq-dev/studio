# [S] Fix CEF audio channel-count OOB read in browser helper

## Goal

`moq_scene::browser::host` never performs an out-of-bounds raw pointer read
when CEF delivers fewer audio channels than requested in
`on_audio_stream_packet`.

Non-goals: rewriting CEF GPU texture import or shared-memory fallback (owned
by
[Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md)),
or startup preflight summary logging (owned by
[Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md)).

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, refined in `/quest-review`):
✅ keep this quest focused on the verified unsafe FFI out-of-bounds read in
`browser/host.rs:1011-1045` (rejected: adding a duplicate helper restart path
over `Helper::instance()`, changing Mach `Event::Texture` wire framing, or
re-probing `Raster::Cpu` in `Helper::instance()` where an already-running
helper persists across page opens and reopening the show already re-probes).

Why this matters:

- In `rs/moq-scene/src/browser/host.rs:1011-1045`, `on_audio_stream_started`
  checks whether CEF's `channels` matches `self.page.open.channels`, sends
  `Event::Failed` asynchronously over the IPC socket on mismatch, and returns
  **without disabling audio packet reads**. Subsequent
  `on_audio_stream_packet` callbacks iterate `0..self.page.open.channels` and
  dereference `*data.add(channel)` past the end of CEF's channel pointer
  array (undefined behavior).

Implementation steps:

1. **Guard CEF audio callback bounds (`rs/moq-scene/src/browser/host.rs`)**:
   - Store the validated active channel count (`Option<usize>`) negotiated in
     `on_audio_stream_started` (setting it to `None` on channel mismatch or
     `on_audio_stream_stopped`) and return immediately from
     `on_audio_stream_packet` if `None`, `data.is_null()`, or `frames <= 0`.
2. **Tests**:
   - Extract the packet-copy / validation helper so a unit test verifies a
     mismatched channel count disables packet reads safely without
     dereferencing past the delivered channel slice.

Validation: `just ci` and `just render-sw` pass (plus
`cargo check -p moq-scene --features cef` where CEF is installed).

## Related

- [Zero-copy CEF browser texture ring, non-blocking GPU completion, and shared-memory fallback](/quest/m0/perf/browser-zero-copy-ring.md) - touches the same `browser/` module
- [Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md) - adds startup preflight logging on helper launch
