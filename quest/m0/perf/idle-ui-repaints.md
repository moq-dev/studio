# [M] Event-driven UI repaints and diffed thumbnail sync

## Goal

`moq-studio`'s egui window stops repainting unconditionally at the canvas
frame rate: visible stage/preview wakes are frame-driven and capped at 60 Hz
(while program compositing and encoding run at full canvas rate, e.g. 120 Hz),
audio meters wake at 20 Hz only while visible, background status transitions
(virtual camera open/errors, go-live preflight probes) wake the UI explicitly
on completion, and the window drops to 0 Hz when minimized or occluded.
Steady-state frames perform zero redundant `egui_wgpu::Renderer` write locks
or thumbnail map rebuilds.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ frame-driven stage
wake capped at 60 Hz for UI preview + 20 Hz audio meters when visible + 0 Hz
when minimized or occluded (rejected: uncapped 120 Hz visible preview wake).

Today `Panels::snapshot` (`rs/moq-studio/src/ui/shell.rs:155`) calls
`ctx.request_repaint_after(Duration::from_secs(1) / framerate)` every frame,
driving full egui layout, text shaping, tessellation, HiDPI swapchain present,
`render.renderer.write()` in `follow_thumbnails` (`shell.rs:1525`, even when
`gone` is empty), and `set_thumbnails` dual-`BTreeMap` rebuilds
(`ui.rs:865` -> `compositor.rs:760`) at 120 Hz even when idle or hidden behind
a game.

- **Event- and visibility-driven wakeups (`ui/shell.rs`, `ui.rs`, `ui/live.rs`, `ui/settings.rs`, `engine.rs`)**:
  Remove the unconditional `ctx.request_repaint_after(1s / framerate)`. Wake
  egui via `ctx.request_repaint()` from the engine when a visible stage or
  thumbnail target publishes a newer frame generation, rate-limited to at most
  60 Hz for UI preview while keeping `program` and encoders at full canvas
  rate. Schedule a 20 Hz repaint only while live audio meters (or active
  animations/timers) are visible. Because Settings (`ui/settings.rs:420-422`)
  renders as a modal over the live stage and displays live state (e.g.,
  virtual camera opening/status and frame counts at `settings.rs:1735-1750`),
  and go-live preflight (`follow_ready`, `ui/live.rs:391`) advances from UI
  polls, wire explicit `ctx.request_repaint()` notifications into background
  state transitions (camera open/fail, preflight probe completion, health
  changes) and use a slow (e.g. 2–4 Hz) counter tick only while live Settings
  counters are shown, dropping to **0 Hz** whenever the window is minimized or
  occluded (`ViewportInfo::minimized` / occluded).
- **Zero-churn thumbnail sync (`ui/shell.rs`, `ui.rs`, `compositor.rs`)**:
  Skip acquiring `render.renderer.write()` in `follow_thumbnails` when `gone`
  is empty. Diff the active thumbnail set against the last sent set before
  calling `compositor.set_thumbnails(...)` so steady-state frames avoid
  locking state and rebuilding two `BTreeMap`s.
- **Verification**: Add tests verifying that (a) minimized/occluded windows
  schedule zero periodic repaints, (b) background vcam open/error and
  preflight completions wake the UI without user input, (c) visible stage
  frames cap UI wakeups at 60 Hz on a 120 Hz canvas while program ticks stay
  at 120 Hz, and (d) unchanged thumbnail sets skip `set_thumbnails` and
  `renderer.write()`.

## Related

- [Delete Scene Graph, Studio Mode, and Multiview](/quest/m0/prune/drop-niche-ui-pages.md) - removes `ui/multiview.rs`, which currently forwards `set_thumbnails`
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - later replaces the remaining UI state lock with lock-free snapshots
