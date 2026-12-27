# [M] Delete native egui app, vcam crates, packaging, and desktop dependencies

## Goal

Delete the `egui` desktop application, virtual camera crates
(`rs/moq-studio-camera`, `rs/moq-studio-v4l2`), desktop `packaging/`
directory, desktop packaging workflows that build `packaging/`, patched
`moq-dev/wgpu` fork, and all desktop-only crate dependencies (`eframe`,
`egui`, `winit`, `arboard`, `rfd`, `keyring-core`, `ashpd`, `zbus-*`,
`x11rb`, `objc2-*`, `resvg`, etc.), leaving `rs/moq-studio` as a minimal
compiling headless binary skeleton with reusable backend modules intact and
`just ci` passing cleanly.

Non-goals: rewriting the headless actor engine or HTTP/WS API (owned by
[Headless mixer daemon](/quest/m0/mixer/README.md)), deleting `moq-scene`'s
CEF/capture/pipewire/publish modules and resolving `zbus` in `Cargo.lock`
(owned by
[Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md)),
or completing the `MoQ Studio` / `dev.moq.studio` rebrand and remaining CI
docs/hygiene (owned by
[Slim CI to headless Linux/JS and finish MoQ Studio rebrand](/quest/m0/retire-desktop/slim-ci-and-rebrand.md)).

## Plan

Decided 2026-12-27 (maintainer `/quest-plan`): ✅ clean break now in
`moq-dev/studio` rather than building alongside the 71k-LOC desktop app.

Implementation steps:

1. **Delete desktop-only crates and packaging**:
   - Remove `rs/moq-studio-camera/`, `rs/moq-studio-v4l2/`, and `packaging/`.
   - Remove the desktop packaging/GUI workflows and actions that build
     `packaging/` or desktop targets in the same PR so `main`'s Nightly never
     runs against deleted files: `.github/actions/flatpak-bundle/`,
     `.github/actions/macos-bundle/`, `.github/actions/windows-installer/`,
     `.github/workflows/flatpak*.yml`, `macos*.yml`, `windows*.yml`,
     `v4l2loopback.yml`, `release*.yml`, and remove their suites from
     `.github/workflows/nightly.yml` and `software-render.yml`.
   - Remove `rs/moq-studio-camera` and `rs/moq-studio-v4l2` from root
     `Cargo.toml` workspace members and `[workspace.dependencies]`.
   - Remove the 10-crate `moq-dev/wgpu` `[patch.crates-io]` block from root
     `Cargo.toml` (only existed for `wgpu::Surface::configure` window resize
     races).
2. **Delete desktop UI, hotkeys, vcam, and desktop harness from `rs/moq-studio`**:
   - Delete `rs/moq-studio/src/ui.rs`, `src/ui/`, `src/kit.rs`, `src/kit/`,
     `src/shots.rs`, `src/ui_tests.rs`, `src/hotkeys.rs`, `src/hotkeys/`,
     `src/vcam.rs`, `src/vcam/`, `src/control.rs`, `src/control/`,
     `tests/control.rs`, `src/mods.rs`, `src/snap.rs`, `src/interact.rs`,
     `src/pointer.rs`, `src/devices.rs`, `src/devices/`, `src/open.rs`,
     `src/recent.rs`, `src/show.rs`, `src/show/`, `src/stream.rs`,
     `src/controls.rs`, `src/browser_helper.rs`,
     `src/inuse.rs`, `src/task.rs`, `src/record/repair.rs`, `build.rs`,
     `moq-studio.manifest`, `assets/`, `mods/`, and `shots/`.
   - Keep reusable headless backend modules (`guests.rs`, `destinations.rs`,
     `sharing.rs`, `ladder.rs`, `mix.rs`, `health.rs`, `uplink.rs`,
     `probe.rs`, `feed.rs`, `record.rs`, `recording_name.rs`) and replace
     `main.rs` / `engine.rs` with a minimal compiling headless stub that drops
     all `capture`/`pipewire`/`cef`/`Grants` usage, so the `moq-scene` cleanup
     quests can remove the remaining `publish`, `portrait`, and `audio_scenes`
     references cleanly while
     [Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md)
     builds the new actor engine.
   - Retain the atomic write helpers in `autosave.rs`, including
     `crate::autosave::write_file` used by `guests.rs`. Separate them from
     the desktop autosave code that depends on `inuse.rs`.
   - Remove the `.unfinished` marker code (`Marker`, `create_marked` and
     callers) and repair tests in `record.rs` together with `record/repair.rs`
     and the `same-file` dependency. Keep exclusive file creation with
     `create_new` so a recording cannot overwrite an existing file.
   - Remove the `moq_browser_helper` `[lib]` cdylib target and all desktop
     dependencies (`eframe`, `egui`, `egui-wgpu`, `egui_kittest`, `winit`,
     `arboard`, `rfd`, `keyring-core`, `ashpd`, `zbus-secret-service-keyring-store`,
     `apple-native-keyring-store`, `windows-native-keyring-store`, `x11rb`,
     `pipewire`, `raw-window-handle`, `objc2-*`, `block2`, `dispatch2`,
     `windows-sys`, `winresource`, `find-msvc-tools`, `cef-dll-sys`, `resvg`,
     `png`, `dirs`, `same-file`, `image`, `qrcodegen`) from
     `rs/moq-studio/Cargo.toml`. (`zbus 5.19.0` leaves `Cargo.lock` once
     `moq-scene`'s `pipewire` feature is also deleted in
     [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md).)
3. **Update repo tooling and instructions**:
   - Update `justfile` to drop `shots`, `mod-pictures`, `v4l2loopback`, and
     desktop feature flags (`capture`, `pipewire`, `cef` on `moq-studio`),
     and drop desktop shell/packaging lints.
   - Update `flake.nix` to remove desktop-only dev tools (`sway`, `grim`,
     `cwebp`, CEF/Flatpak/desktop wrappers) that are no longer needed.
     When removing `devShells.no-cef`, switch `.github/workflows/audit.yml`
     to `nix develop --command just audit` in the same PR. Have
     `.github/workflows/nix-cache.yml` build, publish and verify only the
     default shell, removing the second profile and all `$slim` arguments.
   - Update `AGENTS.md` and `REVIEW.md` for the headless mixer + web studio
     architecture (removing `egui`, `MODS`, `just shots`, and `sway` rules).
4. **Verify**:
   - `just ci`, `actionlint`, and `zizmor --offline .github` pass cleanly.

## Related

- [Slim CI to headless Linux/JS and finish MoQ Studio rebrand](/quest/m0/retire-desktop/slim-ci-and-rebrand.md) - finishes CI cleanup, `CONTRIBUTING.md`, and the `MoQ Studio` rebrand after this PR lands
- [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md) - removes `moq-scene`'s `pipewire` feature (and last `zbus` transitive edge) after this PR lands
