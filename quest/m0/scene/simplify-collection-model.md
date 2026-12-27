# [M] Simplify moq-scene Collection model for single-canvas per-source mixing

## Goal

`moq-scene`'s `Collection`, `Edit`, `Compositor`, and `Sources` model a single
canvas per show and simple per-source audio (`heard`, `gain`, `muted`, `pan`, `delay`)
mixed into the program bus, removing dual-format (`portrait = true`), multi-bus
`[[audio_scenes]]` DAG routing, capture-only `AudioFilter` chains, and
`Scene::recorded` / `Scene::safe` schema fields.

Non-goals: deleting OS capture / CEF / `publish.rs` (owned by
[Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md)),
or changing `Source::Text` / `Effects` / `set_off_air` (owned by
[Fix moq-scene text DoS, effects pool pinning/NaN uniforms, and fail-loud set_off_air](/quest/m0/scene/fix-text-dos-effects-and-off-air.md)).

## Plan

Decided 2026-12-27 (maintainer `/quest-plan` + delegated Round 3 decisions):
✅ drop dual-format (`portrait = true`) from `m0`, and collapse multi-bus
`[[audio_scenes]]` DAG routing and capture-only `AudioFilter` chains into
simple per-source `Audio` mixed directly into the program bus (with per-guest
mix-minus handled by subtracting a guest's own camera audio in the mixer).

Implementation steps:

1. **Remove dual-format (`portrait`) plumbing (`rs/moq-scene/src/format.rs`, `collection.rs`, `edit.rs`, `compositor.rs`, `lib.rs`)**:
   - Delete `rs/moq-scene/src/format.rs` (`Format`, `Placement`).
   - Remove `Collection::portrait`, `Item::portrait`, and `Item::format`, plus
     all portrait render targets and transitions in `Compositor`, and drop
     portrait/`Format` fields from `rs/moq-studio/src/{sharing.rs,health.rs}`.
   - Keep single-canvas vertical shows (e.g. `1080x1920`) working properly in
     `rs/moq-studio/src/sharing.rs`: derive `Encode::size(canvas)` output
     orientation directly from `canvas.height > canvas.width` instead of a
     stored `Format` field so tall single-canvas shows export 9:16 rather than
     pillarboxed 16:9.
2. **Collapse `AudioScene` DAG routing and capture filters (`collection.rs`, `edit.rs`, `source.rs`, `lib.rs`)**:
   - Remove `AudioScene`, `Collection::audio_scenes`, `AudioFilter`, and
     `Audio::filters` (and drop `moq-audio`'s `filter` feature from
     `rs/moq-scene/Cargo.toml` if unused).
   - Keep `Collection::audio: BTreeMap<String, Audio>` with `heard: bool`
     (default `false`), `gain`, `muted`, `pan`, and `delay`. Define the exact
     mixing rule: a source's audio enters the program mix **if and only if**
     `audio.heard && !audio.muted`. Keep placement separate from
     `draft.hear(name)`. Editing an off-air scene must leave the program mix
     untouched, including when the same source is already on program.
   - Discovered guests start in no scene with `heard = false`. The mixer
     sets `heard = true` for newly visible sources when they reach program
     (Take, Cut or direct placement on program), or on explicit **Hear**.
     Revocation removes the guest's layers and clears `heard`. Placement,
     scene switches and revocation all preserve the producer's `muted` flag.
   - Simplify `Sources`'s `moq_audio::bus::Bus` routing to mix every source
     with `heard && !muted` into the program mix, while exposing per-source
     strip handles (or exclusion sets) so the headless mixer can build
     mix-minus return feeds cleanly (program mix minus one guest's camera
     strip).
3. **Drop `Scene::recorded` and `Scene::safe` (`collection.rs`, `edit.rs`, `compositor.rs`)**:
   - Recording always records the program. Keep the compositor's ability
     to cut directly to blank, including mid-transition. The actor uses
     this as the safe target of **Panic** without a saved scene flag.
4. **Update scene file tests and `Collection::VERSION`**:
   - Keep `Collection::VERSION = 1` (Studio is unreleased pre-1.0) with
     clean `serde(deny_unknown_fields)` validation and round-trip tests.
5. **Verify**:
   - Test that off-air placement preserves both an unheard guest and an
     already audible source, and a cut to blank cancels an active fade.
   - `just ci` and `just render-sw` pass.

## Required

- [Delete native egui app, vcam crates, packaging, and desktop dependencies](/quest/m0/retire-desktop/delete-desktop-app.md) - removes `moq-studio` callers of `portrait` and `audio_scenes`

## Related

- [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md) - removes retired source kinds in the same crate
- [Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md) - consumes the simplified single-canvas `Compositor` and program audio bus
