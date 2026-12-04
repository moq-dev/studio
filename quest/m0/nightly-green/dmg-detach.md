# [S] The macOS disk image always detaches

## Goal

`packaging/macos/dmg.sh` never fails because the image's volume is still
busy at detach. The root cause is found and fixed, without adding detach
retries or a sleep. This covers the nightly and release Bundle jobs and the
release's Sign job, which runs the same script.

Alternatively, if a loop of at least 200 arm64 runs never hits the race,
the quest closes with that count instead of a fix, but only once
[the Intel drop](/quest/m0/macos-intel-drop.md) has merged, since the one
failure was on the Intel leg.

## Plan

Seen once, on 2026-11-27:
[run 46037797310](https://github.com/moq-dev/studio/actions/runs/46037797310),
job macOS app / Bundle (x86_64), step Pack (`packaging/macos/dmg.sh`):

```
dmgbuild.core.DMGError: Unable to detach device cleanly: hdiutil: couldn't eject "disk2" - Resource busy
```

It is the only disk-image failure among the nightly, release, and PR Bundle
jobs since the script landed in
[moq-dev/studio#170](https://github.com/moq-dev/studio/pull/170) on
2026-11-16. arm64 has never hit it, and
[the Intel drop](/quest/m0/macos-intel-drop.md) (decided 2026-12-01 by the
maintainer) removes the leg that did. Reproduce on arm64; the Goal's
count-based close applies when no shipped leg hits it. No single PR caused
it, since the script has not changed since then. dmgbuild (pinned at 1.6.7 in
`packaging/macos/dmg-requirements.txt`) already retries the detach
internally, and those retries failed too.

Find out what holds the volume before choosing a fix. The likely suspect is
Spotlight or another system indexer opening the freshly mounted volume. A
`.metadata_never_index` file at the image's root keeps Spotlight off it, but
confirm the culprit first (for example `lsof` on the mount point when the
detach fails). To reproduce, run `dmg.sh` on the bundle in a loop on a macOS
host. It is rare on hosted runners, so count the runs that pass before
calling it fixed.

## Hosts

- macos - dmg.sh runs only on macOS
