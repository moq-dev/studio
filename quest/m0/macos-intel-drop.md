# [S] Studio drops Intel macOS from CI and releases

## Goal

No studio workflow builds, tests, signs, or publishes for x86_64 macOS
(`macos-15-intel`, `x86_64-apple-darwin`). Releases ship
`moq-studio-macos-arm64.dmg` only, and `README.md` says the app runs on
Apple silicon only.

User-visible platform drop, for the release notes: the first release after
this lands no longer ships `moq-studio-macos-x86_64.dmg`, so Intel Macs get
no new studio builds. Give the PR a title that says so, since
`release.yml`'s `--generate-notes` lists PR titles. The maintainer writes
the release notes.

## Plan

Decided 2026-12-01 (maintainer, the cross-repo release model): ✅ drop
x86_64 macOS (`macos-15-intel`, `x86_64-apple-darwin`) from CI,
release checks, and release artifacts (rejected: keeping the Intel bundle).
In the four Nightly runs from 2026-11-22 to 11-30 and the 11-23 release,
the Intel Bundle took 44 to 99 min. It is the only leg whose GPU cannot start Chromium's ANGLE, so
browser sources never ran there.

Where it lives today: the `bundle` and `sign` matrices in
`.github/workflows/macos.yml` (the `macos-15-intel` rows; the "Apple
silicon only" `if:` on Browser sources, which becomes unconditional; and
the comments that go stale with them: the header's "for each
architecture" and "on Apple silicon", and Browser sources' note on the
Intel runners' GPU),
`README.md`'s macOS section, and `quest/m1/try-packaging-macos.md`'s
`-x86_64` mention. Search for any remaining `x86_64-apple-darwin` or Intel
reference in `packaging/macos/`. The Flatpak's x86_64 Linux bundle stays.

## Related

- [The macOS disk image always detaches](/quest/m0/nightly-green/dmg-detach.md) - its one failure was on the Intel leg this removes
