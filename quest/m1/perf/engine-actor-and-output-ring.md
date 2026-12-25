# [L] Decouple Engine state into actor, ArcSwap snapshot, and output ring

## Goal

`moq-studio`'s `program` thread exclusively owns `Compositor` and virtual
cameras with zero shared `Mutex` on the render tick; the UI reads lock-free
immutable snapshots (`Arc<UiSnapshot>`) and sends edits over an async command
channel without holding any lock across egui layout or painting; and
`moq-scene` double/triple-buffers its `program`, `portrait`, and `preview`
textures via a UI-free `OutputRing` so egui samples a completed slot while
`program` renders into the next.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ actor + lock-free
`ArcSwap<UiSnapshot>` + async `Edit` channel + double/triple-buffered output
ring (rejected: splitting out `Compositor` only while keeping a synchronous
`Mutex<Collection>` for UI edits).

Today a single `Engine::state: Mutex<State>` (`rs/moq-studio/src/engine.rs:2032-2156`)
holds `Collection`, `Sources`, `Compositor`, and `cameras`. The `program`
thread holds that mutex across `sync()`, every source GPU import/render,
`compositor.render()`, and `vcam.offer()`. Meanwhile the UI locks the exact
same mutex across 50+ call sites in 16 files — 6–9 times per frame on the
Build screen — holding it across full immediate-mode egui layout, text
shaping, and painting (`ui/layers.rs:74`, `ui/inspector.rs:109`,
`ui/build.rs:218`). In addition, `Compositor` writes directly into single
unbuffered `program`/`preview` textures sampled on the same queue by egui.

- **UI-free `OutputRing` (`rs/moq-scene`)**: Replace single `program`,
  `portrait`, and `preview` textures in `Compositor` with a 2–3 slot ring of
  `Target`s. Each render writes into the next non-presented slot and publishes
  an immutable handle (texture + `Canvas` + generation) that headless, wasm,
  and egui consumers can sample concurrently without mutating compositor
  state.
- **Actor-owned render loop (`rs/moq-studio/src/engine.rs`)**: Move
  `Compositor`, `Sources`, and `cameras` into the `program` thread actor (no
  `Mutex`). Process UI/control-socket mutations (`Edit`, `Undo`/`Redo`,
  `Take`, `Cue`, `SetThumbnails`, `ToggleVcam`, etc.) from a bounded command
  channel at the start of each tick (or immediately waking when idle), and
  publish a fresh immutable `Arc<UiSnapshot>` (containing `Arc<Collection>`,
  undo/redo labels, source statuses/levels, and latest `OutputRing` handles)
  via `ArcSwap` (or an atomic triple-slot publisher).
- **Lock-free UI (`rs/moq-studio/src/ui/`)**: Read `UiSnapshot` once at frame
  start and pass `&UiSnapshot` down through `shell.rs`, `build.rs`, `live.rs`,
  `layers.rs`, `inspector.rs`, `sound.rs`, `settings.rs`, and `add.rs`,
  dispatching user edits via the command sender (zero `engine.state.lock()`
  across layout/paint; preserve immediate optimistic visual feedback where
  drag interactions need zero-frame latency).
- **Verification**: Keep all engine/control-socket/UI tests green, add a
  concurrency stress test verifying `program` tick timing is unaffected by a
  stalled UI frame, and verify under `WLR_BACKENDS=headless sway` that UI
  frame time and `program` tick jitter remain decoupled at 120 fps.

## Required

- [Delete the MODS page and move Guest rooms and Both formats into Settings](/quest/m0/prune/drop-mods-page.md) - transitively finishes the `engine.rs` and UI-page prunes (`compose/published`, `replay/review`, `graph/studio/multiview`, `smart-layout`, `phone-remote`, `audio-layers`, `trim-scene-fx`) before rewriting `Engine::state` and UI modules
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - removes per-source recording tracks from `engine.rs` before moving state ownership onto the program actor

## Related

- [Event-driven UI repaints and diffed thumbnail sync](/quest/m0/perf/idle-ui-repaints.md) - complements lock-free snapshots with frame-driven UI wakes
- [Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md) - moves vcam ownership exclusively onto the program actor
