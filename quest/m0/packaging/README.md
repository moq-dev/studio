# Studio packaging

## Goal

Every release ships a signed and notarized macOS app, an unsigned Windows
installer, and a Linux Flatpak of `moq-studio`, all built in CI. Each artifact
is verified to launch and list devices on its platform, and lands on its own.

## Plan

Decided 2026-10-26 (maintainer): as for the `moq` binary in
[Ship capture and playback](https://github.com/moq-dev/moq/blob/main/quest/parked/cli-packaging.md), moq-studio's defaults
skip any feature that is expensive to build or relies on a system library,
and a `release` feature turns on every backend its platform can load without
one (`capture`, `openh264`, `vaapi`, `nvidia`, and the platform frameworks).
Every artifact builds with `release`, which the Flatpak added. `pipewire` stays out of `release` because it links libpipewire at
load time.

Decided 2026-11-09 (maintainer, /quest-audit): ✅ one quest per platform
(rejected: Related links between the quests that shape the macOS bundle;
leaving one packaging quest). One quest held all three artifacts behind the
Apple identity and the Windows host, though the Flatpak needs neither, and
three quests shaped the macOS app bundle with no link between them. The
macOS app owns that bundle, which `packaging/macos/` now holds.

A release is cut by dispatching `.github/workflows/release.yml` on `main`.
Attest waits for `.github/workflows/release-checks.yml` and the signed macOS
images from the same commit. It attests the Flatpaks and the Windows installer
from the checks, the images and `SHA256SUMS`. Publish verifies the same files
before attaching them from the `release` environment. Add each new artifact's
suite to the checks, name its artifact to match the shared download pattern,
and add its filenames to `verify-assets`. `packaging/flatpak/smoke.sh` is the
Linux launch-and-list check the other platforms mirror.

Decided 2026-11-06 (maintainer, /quest-unblock): Windows ships unsigned until
a release needs SmartScreen reputation. The installer (`packaging/windows/`)
leaves out `cef`, so it has no browser sources.

## Related

- [Ship capture and playback](https://github.com/moq-dev/moq/blob/main/quest/parked/cli-packaging.md) - the same distribution checks for the `moq` binary
