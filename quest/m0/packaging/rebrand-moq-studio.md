# [M] Rebrand Studio surfaces, Flatpak, and Keychain to MoQ Studio (dev.moq.studio)

## Goal

Rebrand every non-signing Studio surface — window title and Wayland/X11 app ID,
app icon SVG, Linux Flatpak manifest/desktop/smoke test/workflow, PipeWire
virtual camera name, OS Keychain service name, local catalog section (if still
present), GitHub release title, package descriptions, docs, and active quests —
from `kixel.live Studio` / `live.kixel.studio` to **MoQ Studio** /
**`dev.moq.studio`**.

Non-goals: flipping Apple signing-coupled macOS identifiers (`CFBundleIdentifier`,
`CMIOExtensionMachServiceName`, `.app` bundle name, `.icns` output name,
`rs/moq-studio-camera`, and `rs/moq-studio/src/vcam/macos.rs`, all owned by
[Flip macOS app bundle, Camera Extension, and signing identifiers to dev.moq.studio](/quest/m0/packaging/rebrand-macos-bundle-id.md));
Keychain fallback reads for `live.kixel.studio` or Flatpak
`~/.var/app/live.kixel.studio/` data migration (clean pre-1.0 cutover);
renaming `moq-studio`, `MOQ_*` env vars, or `join.studio.moq.dev` (already
aligned); touching `kixel-ai/quest`, `nix.kixel.quest`, or `alerts.kixel.quest`
infrastructure URLs; or editing mock snapshots under `quest/m0/ux/mock/`.

## Plan

Decided 2026-12-26 (maintainer, `#471`): ✅ rebrand to **MoQ Studio** with
reverse-DNS identifier **`dev.moq.studio`** (rejected: `Kixel Studio` /
`ai.kixel.studio`; keeping `live.kixel.studio`).

Decided 2026-12-26 (agent, `/quest-import` triage of `#471`):

- ✅ Split the rebrand into this non-signing `[M]` quest plus a separate `[S]`
  quest for the macOS bundle/extension ID flip gated on new Apple signing
  credentials, so Linux/UI/Flatpak/docs work lands immediately without waiting
  on the Apple Developer portal (rejected: holding the whole rebrand behind the
  Apple provisioning profile).
- ✅ Clean pre-1.0 cutover (`v0.0.1`): add no Keychain fallback read for
  `live.kixel.studio` and no Flatpak data migration; existing testers re-enter
  a relay token once (rejected: carrying legacy dual-read migration code before
  1.0).

Triage notes against `#471`:

- `rs/moq-scene/src/composition.rs`, `rs/moq-studio/src/watch.rs`, and
  `rs/moq-studio/src/ui/multiview.rs` were already deleted by PR `#441`, so no
  wire catalog migration (`live.kixel.studio.composition`) exists.
- `rs/moq-studio/src/ui/dark.rs` is deleted by open PR `#446`; update its two
  macOS permission hints (`dark.rs:119,137`) only if the file still exists when
  this quest runs.
- `rs/moq-scene/src/publish.rs:34,40` (`SECTION = "live.kixel.studio"`) is
  local-only (never sent on the wire) and slated for deletion in
  [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md);
  rename it to `"dev.moq.studio"` only if it still exists.
- PR `#467` (Lucide icon pre-baking) already merged on `main`, so
  `rs/moq-studio/build.rs` icon paths are at lines 117 and 136.

Implementation steps:

1. **Icon SVG and `build.rs` (`packaging/`, `rs/moq-studio/build.rs`)**:
   - `git mv packaging/live.kixel.studio.svg packaging/dev.moq.studio.svg`.
   - Update `rs/moq-studio/build.rs:1,117` to read
     `../../packaging/dev.moq.studio.svg`.
   - **Keep** `out.join("live.kixel.studio.icns")` at `rs/moq-studio/build.rs:136`
     unchanged in this quest so `packaging/macos/bundle.sh` and `Info.plist`
     stay green until
     [rebrand-macos-bundle-id](/quest/m0/packaging/rebrand-macos-bundle-id.md)
     flips the macOS bundle atomically.
2. **Rust app metadata, PipeWire, Keychain, and local catalog**:
   - `rs/moq-studio/src/main.rs:1,827,830`: update doc comment,
     `.with_title("MoQ Studio")`, and `.with_app_id("dev.moq.studio")`.
   - `rs/moq-studio/src/vcam/pipewire.rs:31`: `const DESCRIPTION: &str = "MoQ Studio";`.
   - `rs/moq-studio/src/stream.rs:503`: `const SERVICE: &str = "dev.moq.studio";`
     (no legacy fallback read).
   - `rs/moq-scene/src/publish.rs:34,40`: rename `SECTION` and `#[serde(rename)]`
     to `"dev.moq.studio"` if the local catalog section still exists.
   - `rs/moq-studio/src/ui/dark.rs:119,137`: update `"kixel.live Studio"` to
     `"MoQ Studio"` if the file still exists.
   - Update any tests referencing the old strings.
3. **Linux Flatpak packaging and workflows**:
   - `git mv packaging/flatpak/live.kixel.studio.yml packaging/flatpak/dev.moq.studio.yml`.
   - `git mv packaging/flatpak/live.kixel.studio.desktop packaging/flatpak/dev.moq.studio.desktop`.
   - Update `id: dev.moq.studio`, `Name=MoQ Studio`, `Icon=dev.moq.studio`, and
     install paths inside `packaging/flatpak/dev.moq.studio.{yml,desktop}`.
   - Update `packaging/flatpak/smoke.sh:31,67,87,102,107,144,150` for
     `dev.moq.studio` (`~/.var/app/dev.moq.studio/data`, `app_id`, `flatpak`
     invocations).
   - Update `.github/workflows/flatpak.yml:58,60` (plus
     `.github/actions/flatpak-bundle` / `.github/workflows/flatpak-cached.yml`
     if PR `#481` has landed).
4. **Release title, metadata, docs, and active quests**:
   - `.github/workflows/release.yml:141`: `--title "MoQ Studio $VERSION"`.
   - `AGENTS.md:1`, `flake.nix:2`, `js/join/package.json:6`.
   - `README.md`: update `# MoQ Studio`, `flatpak run dev.moq.studio`, Linux
     PipeWire/v4l2loopback `"MoQ Studio"`, and the `dev.moq.studio` local
     catalog section if still documented. Keep the macOS
     `"/Applications/kixel.live Studio.app/..."` / drag-to-Applications lines
     accurate until `rebrand-macos-bundle-id.md` renames the `.app` bundle.
   - Update active quests citing the renamed SVG/Flatpak paths
     (`quest/m0/packaging/windows.md`,
     `quest/m0/onboarding/recording-feedback-and-flatpak-folder.md`,
     `quest/m0/ci-speed/hosted-windows-and-flatpak-mbx.md`,
     `quest/m0/vcam/README.md` if still present); leave macOS bundle/extension
     references in `quest/m1/signing-renew.md` and `quest/m1/try-vcam-macos.md`
     for `rebrand-macos-bundle-id.md`.
5. **Validate**:
   - Run `just ci` and `git grep -n 'kixel\.live\|live\.kixel'` (confirming
     only the macOS bundle/extension/signing surfaces owned by
     `rebrand-macos-bundle-id.md` remain).
   - Per `CONTRIBUTING.md`, dispatch `flatpak.yml` (and `macos.yml`, because
     `rs/moq-studio/build.rs` changed) on the PR branch and confirm both pass.

## Related

- [#471](https://github.com/moq-dev/studio/issues/471) - parent rebrand issue (`## Closes` is owned by [rebrand-macos-bundle-id](/quest/m0/packaging/rebrand-macos-bundle-id.md) so the issue stays open until macOS bundle/extension IDs flip too)
- [Flip macOS app bundle, Camera Extension, and signing identifiers to dev.moq.studio](/quest/m0/packaging/rebrand-macos-bundle-id.md) - second half of `#471` gated on the new Apple Developer ID provisioning profile
- [Enable OIDC mbx and Flathub SDK caching on hosted Windows and Flatpak jobs](/quest/m0/ci-speed/hosted-windows-and-flatpak-mbx.md) - open PR `#481` edits `.github/workflows/flatpak.yml` and adds `.github/actions/flatpak-bundle`
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - open PR `#446` deletes `rs/moq-studio/src/ui/dark.rs`
- [Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md) - removes `rs/moq-scene/src/publish.rs`'s local `SECTION`
- [Surface recording completion and failures and unlock Flatpak folder choice](/quest/m0/onboarding/recording-feedback-and-flatpak-folder.md) - edits `packaging/flatpak/*.desktop` and `*.yml`
- [feat(studio): pre-bake Lucide icons and remove egui_extras](https://github.com/moq-dev/studio/pull/467) - already merged on `main`; moved `rs/moq-studio/build.rs` icon paths to lines 117 and 136
