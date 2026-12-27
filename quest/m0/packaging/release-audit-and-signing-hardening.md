# [S] Gate releases on cargo-deny audit, isolate macOS signing from Homebrew, and harden CI workflows

## Goal

Prevent releases from shipping with unreviewed RustSec advisories or unpinned
build-time Homebrew mutations inside the `release` environment: wire
`just audit` into `release-checks.yml`, resolve `#554` (`RUSTSEC-2026-0724` on
`zbus 5.19.0`) with an explicit documented `deny.toml` exception, isolate
macOS `sign` from `brew install ffmpeg` before DMG upload, guard `release.yml`'s
`attest` job with `environment: release` + `refs/heads/main`, and clean up the
`join.yml` / `nightly.yml` / Windows packaging script fragilities.

Non-goals: replacing Inno Setup (`packaging/windows/build.sh:20` pins 7.1.1
whose `license.txt` permits commercial use), or upgrading `zbus` to 6.0
upstream in `ashpd`/`accesskit_unix`/`secret-service`.

## Plan

Decided 2026-12-27 (maintainer delegated all decisions during `/quest-plan`):
✅ add `just audit` to `release-checks.yml` AND explicitly allowlist
`RUSTSEC-2026-0724` in `deny.toml` with rationale (rejected: leaving releases
ungated on RustSec; blocking releases indefinitely on upstream `zbus 6` ports
in `ashpd`, `accesskit_unix`, and `secret-service`).

Implementation steps:

1. **Gate releases on `just audit` & resolve `#554` (`.github/workflows/release-checks.yml`, `deny.toml`)**:
   - Add an `audit` job to `.github/workflows/release-checks.yml` running
     `just audit` so a failing RustSec advisory or yanked crate blocks release
     builds and dry runs.
   - Add `RUSTSEC-2026-0724` (`zbus 5.19.0` D-Bus header DoS) to
     `deny.toml`'s `[advisories].ignore` with a clear rationale (Studio is a
     desktop client, not a system-bus D-Bus service; blocked upstream by
     `ashpd 0.13`, `accesskit_unix 0.21`, and `secret-service 5.2` pinning
     `zbus ^5`) so scheduled `Audit` and `release-checks.yml` return green.
2. **Isolate macOS signing & attestation boundaries (`.github/workflows/macos.yml`, `.github/workflows/release.yml`, `.github/actions/macos-bundle/action.yml`)**:
   - In `.github/workflows/macos.yml`, stop running unpinned `brew install ffmpeg`
     inside `sign` (`environment: release`) between `Verify` and `Upload`:
     upload the verified signed DMG *before* running `smoke.sh` (or run
     `smoke.sh` + FFmpeg check in a separate downstream job without `release`
     secrets/credentials and without mutating the uploaded artifact).
   - Remove or pin unpinned `brew install ninja` in
     `.github/actions/macos-bundle/action.yml:25` (e.g. fetch/verify a
     SHA-256-pinned Ninja binary or use a pinned tool from Nix/actions).
   - Add `environment: release` and `github.ref == 'refs/heads/main'` protection
     to `.github/workflows/release.yml`'s `attest` job (and/or verify tag claim
     before minting permanent SLSA attestations) so attestations cannot be
     created outside the protected `release` environment.
3. **Fix `join.yml`, CI pin drift, and Windows build-script hygiene**:
   - `.github/workflows/join.yml`: stop hardcoding stale `bun-version: "1.4.4"`
     (align with the repo's pinned Nix `bun` version). Keep
     `--ignore-scripts` on `libav-cache` hits so root `postinstall` never
     wipes the Nix-built `moq/js/libav/dist` when Nix is not installed.
   - Standardize `setup-mbx` pinned SHA across `flatpak-cached.yml`,
     `windows-cached.yml`, `windows-build.yml`, `macos-check.yml`,
     `macos-cached.yml`, `software-render.yml`, and `v4l2loopback.yml`.
   - Remove the copy-pasted macOS `Camera.plist` / `camera.entitlements.plist`
     entries from `.github/workflows/nightly.yml:54`'s `windows` suite filter.
   - Narrow `.github/actions/flatpak-bundle/action.yml:36,52`'s Flathub SDK
     cache key to the runtime/SDK version rather than the full manifest file
     hash.
   - `packaging/windows/moq-studio.iss:15`: strip semver pre-release suffix for
     `VersionInfoVersion` so pre-release versions (`0.1.0-rc.1`) do not fail
     `ISCC.exe`.
   - `packaging/windows/build.sh:37,46`: append to caller `RUSTFLAGS` instead
     of clobbering it, and verify static CRT linkage via PE import table
     inspection (`llvm-readobj --coff-imports` / `dumpbin /dependents`) instead
     of `grep` over binary strings.
   - `rs/moq-studio/build.rs:219-227`: gate MSVC-only `/MANIFEST:EMBED` flags
     on `CARGO_CFG_TARGET_ENV == "msvc"`.
4. **Validation**:
   - `just ci`, `just audit`, and `actionlint` pass.
   - Dispatch `macos.yml`, `windows.yml`, `flatpak.yml`, `join.yml`, and
     `release.yml` (`dry_run=true`) on the branch per `CONTRIBUTING.md`.

## Closes

- [#554](https://github.com/moq-dev/studio/issues/554)
