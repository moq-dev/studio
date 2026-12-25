# [M] Run interactive UI behavior tests on CPU in just ci

## Goal

Interactive UI behavior tests run headless on CPU inside `just ci` and
`queue.yml` instead of sitting behind `#[ignore]` in
[`rs/moq-studio/src/shots.rs`](/rs/moq-studio/src/shots.rs) (Lavapipe-only
nightly), catching UI interaction, focus, layout, and modal regressions on
every PR in seconds.

Non-goals: moving pixel-exact screenshot views (`just shots`) off Mesa
Lavapipe, rewriting visual snapshot determinism checks, or duplicating
`shots.rs` `settle()` frame reductions (owned by
[Speed up Software render](/quest/m0/ci-speed/software-render-fast.md)).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Try `wgpu` 30's built-in `noop` backend (`Backends::NOOP` with
  `NoopBackendOptions { enable: true }`) first via a test-only `Gpu::noop()`
  constructor so `Studio`, `Engine`, `Compositor`, `RenderState`, and
  `Registered` run unchanged on CPU in `just test-rust` with zero production
  branches; fall back to a `Textures::Null` + no-GPU `Engine` test seam only
  if `moq_video::render::request_device` or compositor pipelines reject the
  no-op adapter (rejected: page-level `egui_kittest` harnesses only, which
  leave cross-page interactions in nightly Lavapipe; waiting on `m1/perf`'s
  `UiSnapshot` actor, which leaves `m0` UI work unguarded).

Why this matters:

- All 33 explicit interactive behavior tests in `shots.rs` (pads, Add, Drop,
  Inspector, Settings, Palette, Show menu, keyboard focus) sit behind
  `#[ignore = "draws on a GPU; run with \`just shots\`"]` and are skipped by
  `just ci` and `queue.yml`. Re-reviewing PRs `#250`–`#280` (`#355`) caught
  12+ shipped UI bugs (`#355`, `#414`, `#416`, `#417`, `#418`, `#366`, `#368`)
  that local/queue CI missed.
- `rs/moq-studio/src/ui.rs:300-320` only uses `eframe::egui_wgpu::RenderState`
  for `Registered` texture IDs (plus `fx::Fx` and `multiview`, both slated for
  deletion in `quest/m0/prune/`), and `ui/add.rs:2753`, `ui/mixer.rs:1787`,
  `interact.rs:667`, and `kit/widgets.rs:1498` already run headless CPU
  `egui_kittest::Harness` tests in `just ci`.

Implementation steps:

1. **Try `wgpu::Backends::NOOP` first (`rs/moq-studio/Cargo.toml`, `rs/moq-studio/src/engine.rs`)**:
   - Enable `wgpu`'s `noop` feature under `[dev-dependencies]` and add a
     `#[cfg(test)]` `Gpu::noop()` constructor beside `Gpu::new` using
     `Backends::NOOP` and `NoopBackendOptions { enable: true }`.
   - Verify `moq_video::render::request_device`, `Compositor::new`,
     `eframe::egui_wgpu::RenderState`, and `egui_kittest::Harness` run a full
     `Studio` window on CPU with zero Vulkan/Lavapipe dependency and zero
     production code changes.
2. **Fallback seam only if `Backends::NOOP` is rejected (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/shell.rs`, `rs/moq-studio/src/engine.rs`)**:
   - Only if `moq_video::render::request_device` or compositor pipelines fail
     on the no-op adapter, introduce a minimal `Textures` abstraction
     (`Textures::Wgpu(RenderState)` vs `Textures::Null`) and a `#[cfg(test)]`
     no-GPU `Engine` constructor backed by in-memory `Collection`/`History`/
     `Autosave`, allowing no-op `fx::Fx` and `multiview` until `quest/m0/prune/`
     deletes them.
3. **Move non-pixel UI behavior tests out of `shots.rs` into `just test-rust`**:
   - Split interactive behavior tests (e.g., `a_scene_removes_from_its_pad`,
     `a_click_takes_and_the_panic_key_cuts`, `the_palette_finds_and_runs_anything`,
     `settings_change_the_show_and_move_the_guests`, `an_edit_being_typed_saves_on_the_way_out`,
     `add_places_a_card_in_one_click`, `a_refused_drop_keeps_clear_of_the_quick_start`,
     `the_show_menu_switches_shows`, `a_layer_menu_edits_its_layer`,
     `the_studio_locks_adds_and_mutes`, `add_invites_and_places_guests`,
     `a_guests_link_scrolls_into_view`, `a_narrow_window_picks_a_page_from_its_menu`,
     and any other surviving behavior tests that do not assert rendered pixels
     or real H.264/relay streams) into a dedicated `ui_tests` module running
     un-ignored on CPU in `just test-rust`.
   - Keep `shots.rs` strictly for GPU-rendered visual views (`views!` macro)
     and any test that explicitly inspects rendered GPU pixels or live relays.

Validation: `just ci` passes with the moved behavior tests running un-ignored
(and completing in a few seconds), and `just shots` still passes for all
visual views.

## Hosts

- linux - verifies both `just ci` (new CPU UI tests) and `just shots` on Lavapipe

## Related

- [Speed up Software render: faster shots settle, parallel Render/Shots, and OIDC mbx](/quest/m0/ci-speed/software-render-fast.md) - speeds up the remaining Lavapipe `just shots` visual suite
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - removes `fx::Fx`, simplifying `Textures::Null`
- [Delete Scene Graph, Studio Mode, and Multiview](/quest/m0/prune/drop-niche-ui-pages.md) - removes `multiview` and its `RenderState` clone
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - later replaces `State` locking with `Arc<UiSnapshot>`
