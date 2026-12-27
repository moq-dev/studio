# [M] Drop CEF, OS capture, grants, and per-source tracks from moq-scene

## Goal

`rs/moq-scene` supports strictly headless sources (`broadcast`, `image`,
`media`, `color`, `text`, and nested `scene`) with zero CEF browser helper or
IPC code, zero OS device capture or PipeWire/portal grant code, zero
per-source H.264/Opus track publishing, and zero post-prune dead code.

Non-goals: removing dual-format (`portrait`) or `AudioScene` DAG routing
(owned by
[Simplify moq-scene Collection model for single-canvas per-source mixing](/quest/m0/scene/simplify-collection-model.md)),
or changing `Source::Text` / `Effects` behavior (owned by
[Fix moq-scene text DoS, effects pool pinning/NaN uniforms, and fail-loud set_off_air](/quest/m0/scene/fix-text-dos-effects-and-off-air.md)).

## Plan

Decided 2026-12-27 (maintainer `/quest-plan`): ✅ pure headless sources only
in `moq-scene` — delete `capture`, `pipewire`, `grant`, `publish`, and `cef`
(~11k+ LOC). Native cameras and screens enter as MoQ broadcasts from
`moq-dev/obs`, `moq-cli`, or the browser studio.

Implementation steps:

1. **Delete CEF browser engine (`rs/moq-scene/src/browser/`, `src/bin/browser-helper.rs`, `tests/browser.rs`)**:
   - Remove the `cef` Cargo feature, `[[bin]] name = "moq-browser-helper"`,
     and all CEF/IPC/DMA-BUF/Mach/DX12/Wayland/X11/Windows-sandbox
     dependencies from `rs/moq-scene/Cargo.toml`.
   - Remove `Source::Browser`, `Error::Browser`, and browser source paths from
     `collection.rs`, `source.rs`, `compositor.rs`, and `lib.rs`.
2. **Delete OS capture and portal grants (`rs/moq-scene/src/grant.rs`)**:
   - Remove the `capture` and `pipewire` Cargo features from
     `rs/moq-scene/Cargo.toml`. Removing `pipewire` removes the last
     transitive `moq-video/pipewire` → `ashpd` → `zbus 5.19.0` dependency
     from `Cargo.lock`, allowing the `RUSTSEC-2026-0724` ignore entry in
     `deny.toml` to be deleted.
   - Remove `Source::Camera`, `Source::Display`, `Source::Window`,
     `Source::PickedDisplay`, `Source::PickedWindow`, `Source::Microphone`,
     `Source::SystemAudio`, `Grants`, and `Error::Grants`.
3. **Delete per-source track publishing (`rs/moq-scene/src/publish.rs`)**:
   - Remove `rs/moq-scene/src/publish.rs` and all per-source H.264/Opus
     encoding and local `sources` catalog publishing from `source.rs`,
     `media.rs`, and `lib.rs` (salvaging the `publish.rs` removal approach
     from PR `#519`), and drop the corresponding `moq_scene::publish`
     references in `rs/moq-studio/src/{health.rs,record.rs}`.
4. **Remove verified post-prune leftovers**:
   - Delete dead `since` / `program_since` timeline plumbing in `compositor.rs`
     (`program_start`, `program_shown`, `program_since()`, `Switch.from_start`,
     `Output.start`, `Thumb.start`, `Nest.since`, `Nesting::drawn`) and dead
     `Collection::refuses` machinery beyond scene existence checks.
   - Remove the `Ease` re-export from `lib.rs` and make the enum private
     in `collection.rs`. Drop unused `In`, `Out` and `ALL`. Preserve
     `Transition::progress` and test its `Linear` fade and `InOut` slide
     and wipe curves.
5. **Verify**:
   - Update `justfile` `render-sw` to drop `render_sw_layers`,
     `render_sw_browser`, and `render_sw_pipewire`.
   - Refresh `Cargo.lock`, remove the `RUSTSEC-2026-0724` ignore from
     `deny.toml`, and verify `just ci`, `just render-sw`, and `just audit`
     pass with zero `zbus` advisories.

## Required

- [Delete native egui app, vcam crates, packaging, and desktop dependencies](/quest/m0/retire-desktop/delete-desktop-app.md) - removes `moq-studio` callers of retired `moq-scene` source kinds and `publish.rs`

## Related

- [Simplify moq-scene Collection model for single-canvas per-source mixing](/quest/m0/scene/simplify-collection-model.md) - simplifies `Collection` in the same crate
