# [M] Generate and ship third-party license notices in every release package

## Goal

Generate deterministic third-party license notices covering every linked Cargo
crate (including `jpeg-encoder`'s IJG notice cited in `deny.toml:34-37` and
`epaint_default_fonts`) and every bundled non-Cargo payload (fonts, Lucide
icons, and CEF/Chromium on macOS), install them into every shipped release
artifact (Linux Flatpak, macOS `.app`/`.dmg`, and Windows installer), and
verify their presence and completeness in each package's smoke and release
checks.

Non-goals: altering `cargo deny` policy rules beyond updating the `#499`
comment in `deny.toml`, or adding new visible UI chrome for license text.

## Plan

Verified scope on `main` (note `#499` predated `#517`'s Windows installer, so
all three shipped formats are in scope):

- **Linked Cargo dependencies**: cover runtime/linked crates resolved for each
  shipped package's feature set (`jpeg-encoder` carries `(MIT OR Apache-2.0)
  AND IJG` via `moq-video`; `openh264-sys2` is linked via `release` and keeps
  Cisco's BSD-2-Clause notice nested at `upstream/LICENSE` with no root license
  file; `epaint_default_fonts` keeps its `OFL-1.1` / `Ubuntu-font-1.0` notices
  nested under `fonts/`; `libbz2-rs-sys` is a build-dependency only of
  `cef-dll-sys` via `download-cef` and is not linked into shipped binaries).
  Reuse the third-party notice texts `moq/` already maintains
  (`moq/LICENSE-OPENH264`, `moq/LICENSE-OPUS`, `moq/LICENSE-IJG`) where
  applicable.
- **Bundled non-Cargo assets missed by Cargo**:
  - Five `.ttf` fonts and their in-repo OFL license files:
    `rs/moq-scene/assets/NotoSans-SemiBold.ttf` (`notosans.OFL.txt`) and
    `rs/moq-studio/assets/fonts/{Inter.ttf,BarlowCondensed-Bold.ttf,BarlowCondensed-SemiBold.ttf,JetBrainsMono-Medium.ttf}`
    (`inter.OFL.txt`, `barlowcondensed.OFL.txt`, `jetbrainsmono.OFL.txt`).
  - Lucide icon set ISC license (`rs/moq-studio/assets/icons/LICENSE`).
  - macOS CEF/Chromium notices: check CEF's `LICENSE.txt` into the repo as a
    static notice (because `download-cef` 3.0.0's `extract_target_archive`
    deletes `LICENSE.txt` when unpacking CEF), and copy `CREDITS.html` from
    beside the framework `bundle.sh` discovers (`dirname "${frameworks[0]}"`,
    where `download-cef` nests it under `$cef/<os_arch>/`).

Implementation steps:

1. **In-repo deterministic notice generator**:
   - Build a small in-repo deterministic notice generator that reads
     `cargo metadata --locked`, inspects crate manifests and license files
     (reusing `moq/LICENSE-*` and handling nested notices like `openh264-sys2`
     and `epaint_default_fonts`), and incorporates the static non-Cargo notice
     entries (the five bundled OFL fonts, Lucide ISC license, and static
     checked-in CEF `LICENSE.txt` alongside `CREDITS.html` from
     `dirname "${frameworks[0]}"`).
   - Produce a deterministic, sorted third-party notice bundle across Linux
     (Flatpak), macOS, and Windows packaging runners without `cargo-about` or
     Nix-only dependencies, and fail loud if any linked crate or bundled asset
     lacks a license text or goes stale.
2. **Install notices in all three release packages**:
   - **Flatpak** (`packaging/flatpak/live.kixel.studio.yml:46-51`): install the
     generated notices and bundled non-Cargo licenses into
     `/app/share/licenses/live.kixel.studio/` (matching the manifest's `id`).
   - **macOS** (`packaging/macos/bundle.sh:43-83`): install the generated
     notices, non-Cargo licenses (including the static checked-in CEF
     `LICENSE.txt`), and CEF's `CREDITS.html` copied from
     `dirname "${frameworks[0]}"` into `Contents/Resources/licenses/` before
     code signing and DMG creation.
   - **Windows** (`packaging/windows/build.sh:36-50`,
     `packaging/windows/moq-studio.iss:35-36`): generate/stage the notices and
     install them into `{app}\licenses\`.
3. **Verify inside every built package**:
   - Extend `packaging/flatpak/smoke.sh`, `packaging/macos/smoke.sh`, and
     `packaging/windows/smoke.sh` (and release verification in
     `.github/workflows/release.yml:119-145` where applicable) to assert the
     installed notice files exist, are non-empty, and include the expected
     attributions (including IJG, bundled OFL fonts, Lucide, and CEF/Chromium
     on macOS).
4. **Update Nightly suite inputs and `deny.toml`**:
   - Add the notice generator and any new static notice files (such as CEF's
     checked-in `LICENSE.txt`) to the `flatpak`, `macos-app`, and
     `windows-installer` suite input lists in `.github/workflows/nightly.yml`
     per `CONTRIBUTING.md`.
   - Update the `#499` comment at `deny.toml:34-36` once release packages ship
     the IJG and third-party notices.

Validation: `just ci` passes; the notice generator check passes cleanly;
dispatch `flatpak.yml`, `macos.yml`, `windows.yml`, and `release.yml`
(`dry_run=true`) on the PR branch per `CONTRIBUTING.md`.

## Closes

- [#499](https://github.com/moq-dev/studio/issues/499)

## Related

- [Gate releases on cargo-deny audit, isolate macOS signing from Homebrew, and harden CI workflows](/quest/m0/packaging/release-audit-and-signing-hardening.md) - also edits `deny.toml` and packaging/release workflows
- [Rebrand Studio surfaces, Flatpak, and Keychain to MoQ Studio (dev.moq.studio)](/quest/m0/packaging/rebrand-moq-studio.md) - renames Flatpak `id` from `live.kixel.studio` to `dev.moq.studio`, affecting `/app/share/licenses/<id>`
