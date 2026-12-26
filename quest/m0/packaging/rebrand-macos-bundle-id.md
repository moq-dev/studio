# [S] Flip macOS app bundle, Camera Extension, and signing identifiers to dev.moq.studio

## Goal

Flip the macOS `.app` bundle, CoreMediaIO Camera Extension, CEF helper bundles,
`.icns` icon filename, codesign profile checks, macOS workflows, and macOS
virtual camera code from `kixel.live Studio` / `live.kixel.studio` to **MoQ
Studio** / **`dev.moq.studio`** (Camera Extension **`dev.moq.studio.camera`**),
completing `#471` once the matching Apple Developer ID provisioning profile is
provisioned.

Non-goals: non-signing Studio UI, Flatpak, PipeWire, Keychain, or release title
rebranding (owned by
[Rebrand Studio surfaces, Flatpak, and Keychain to MoQ Studio (dev.moq.studio)](/quest/m0/packaging/rebrand-moq-studio.md));
automatic removal of v0.0.1's `live.kixel.studio.camera` extension on existing
test Macs (clean pre-1.0 cutover); or annual certificate renewal (tracked in
[The Apple signing identity is renewed](/quest/m1/signing-renew.md)).

## Plan

Decided 2026-12-26 (maintainer, `#471`): ✅ rebrand to **MoQ Studio** with
reverse-DNS identifier **`dev.moq.studio`** and Camera Extension
**`dev.moq.studio.camera`** (rejected: `Kixel Studio` / `ai.kixel.studio`;
keeping `live.kixel.studio`).

Why this quest is separate and waits on Apple signing setup:

- `packaging/macos/sign.sh:49-51` decodes `Contents/embedded.provisionprofile`
  and aborts unless `Entitlements:com.apple.application-identifier` equals
  `$team.<bundle-id>`. Changing `CFBundleIdentifier` before creating the new
  App ID / provisioning profile and updating the `release` environment's
  `APPLE_PROVISIONING_PROFILE` secret breaks signed releases.

Implementation steps:

1. **Flip macOS plists, entitlements, and packaging scripts (`packaging/macos/`)**:
   - `packaging/macos/Info.plist`: `CFBundleDisplayName` and `CFBundleName` ->
     `MoQ Studio`; `CFBundleIconFile` -> `dev.moq.studio`;
     `CFBundleIdentifier` -> `dev.moq.studio`.
   - `packaging/macos/Camera.plist`: `CFBundleDisplayName` and `CFBundleName`
     -> `MoQ Studio Camera`; `CFBundleIdentifier` -> `dev.moq.studio.camera`;
     `CMIOExtensionMachServiceName` -> `D7D5SDDB5Z.dev.moq.studio.camera`.
   - `packaging/macos/Helper.plist`: `CFBundleIdentifier` ->
     `dev.moq.studio.helper`.
   - `packaging/macos/camera.entitlements.plist`:
     `com.apple.security.application-groups` ->
     `D7D5SDDB5Z.dev.moq.studio.camera`.
   - `packaging/macos/bundle.sh:31,50,63,66,76`: `dev.moq.studio.icns`,
     `dev.moq.studio.helper${suffix:+.$suffix}`, and
     `dev.moq.studio.camera.systemextension`.
   - `packaging/macos/sign.sh:50-51`: validate `$team.dev.moq.studio`.
   - `packaging/macos/dmg.py:11`: `dev.moq.studio.icns`.
   - `packaging/macos/smoke.sh:61,113`:
     `dev.moq.studio.camera.systemextension` and
     `tell application id "dev.moq.studio" to quit`.
2. **Rename the generated macOS icon (`rs/moq-studio/build.rs:136`)**:
   - Change `out.join("live.kixel.studio.icns")` to
     `out.join("dev.moq.studio.icns")`.
3. **Flip macOS Camera Extension and vcam host code**:
   - `rs/moq-studio-camera/src/lib.rs:17,26,29`: `APP = "dev.moq.studio"`,
     `EXTENSION = "dev.moq.studio.camera"`, `NAME = "MoQ Studio"`.
   - `rs/moq-studio-camera/src/extension.rs:139,334,411`: error domain
     `"dev.moq.studio.camera"`, model `"MoQ Studio"`, sink `"MoQ Studio sink"`.
   - `rs/moq-studio/src/vcam/macos.rs:101,106,305,324,326-328,413`: `"MoQ Studio"`
     in user-facing messages and `"dev.moq.studio.vcam"` /
     `"dev.moq.studio.vcam.devices"` dispatch queue labels.
4. **Flip macOS CI workflows, docs, and active quests**:
   - `.github/actions/macos-bundle/action.yml:31,37,48,64`: `"MoQ Studio.app"`.
   - `.github/workflows/macos.yml:73,111,155,158,165,168,196-198,202`:
     `"MoQ Studio.app"` and profile comment (`dev.moq.studio`).
   - `README.md:25,30,1772`: `MoQ Studio`,
     `"/Applications/MoQ Studio.app/Contents/MacOS/moq-studio"`, and macOS
     virtual camera name.
   - Update `quest/m1/signing-renew.md` (with the new provisioning profile ID
     and `dev.moq.studio`) and `quest/m1/try-vcam-macos.md` (`"MoQ Studio"`,
     `dev.moq.studio.camera`) if still open.
5. **Validate**:
   - Run `just ci` and confirm `git grep -n 'kixel\.live\|live\.kixel'` leaves
     zero stale identifiers once both rebrand quests have landed.
   - Dispatch unsigned checks on the PR branch (`macos.yml` and `release.yml`
     with `dry_run=true`) and confirm `bundle.sh`, unsigned `sign.sh`, and
     `smoke.sh` succeed. Do **not** add a dispatchable `sign` input to
     `macos.yml` or loosen the `release` environment's protected-branch rule.
   - Swap the `release` environment's `APPLE_PROVISIONING_PROFILE` secret as
     this PR lands on `main` (not earlier, while `main`'s `sign.sh:50` still
     checks `live.kixel.studio`), and make the first signed release from `main`
     the end-to-end verification of `sign.sh`, `notarize.sh`,
     `codesign --verify --strict --deep`, `xcrun stapler validate`, and
     `spctl --assess`.

## Waiting

- Maintainer (action): create the Apple App ID `dev.moq.studio` + camera extension `dev.moq.studio.camera` + app group (`D7D5SDDB5Z.dev.moq.studio.camera`), and issue a Developer ID provisioning profile for `dev.moq.studio` with the System Extension capability (store it in 1Password alongside `apple-developer-id-profile` so the `release` environment's `APPLE_PROVISIONING_PROFILE` secret can be swapped as this PR lands on `main`, without breaking `main` releases beforehand); verify by decoding the profile locally (`security cms -D -i <profile>`) and confirming `Entitlements:com.apple.application-identifier` is `D7D5SDDB5Z.dev.moq.studio` and `Entitlements:com.apple.developer.system-extension.install` is `true`.

## Closes

- [#471](https://github.com/moq-dev/studio/issues/471)

## Related

- [Rebrand Studio surfaces, Flatpak, and Keychain to MoQ Studio (dev.moq.studio)](/quest/m0/packaging/rebrand-moq-studio.md) - first half of `#471` covering all non-signing surfaces
- [The Apple signing identity is renewed](/quest/m1/signing-renew.md) - tracks the Developer ID certificate and provisioning profile ID replaced by this quest
- [Fix macOS fullscreen chrome, first-launch TCC prompt, and notarization packaging](/quest/m0/cross-platform/macos-chrome-permissions-and-bundle-hardening.md) - open PR `#485` edits `packaging/macos/Info.plist` and `packaging/macos/notarize.sh`
- [The macOS virtual camera reaches apps on a Mac](/quest/m1/try-vcam-macos.md) - verifies the signed macOS Camera Extension under the new name and bundle ID
