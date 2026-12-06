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
2026-11-16. No single PR caused it, since the script has not changed since.
dmgbuild (pinned at 1.6.7) tried the detach 5 times over about 20 seconds.

What is known, from `fs_usage`, root `lsof`, and forced holds on an arm64
macOS 27.2 host:

- "couldn't eject" means the unmount succeeded and the whole-disk device
  stayed open. A held file on the volume reads "couldn't unmount" instead;
  a reader of the backing image file blocks neither. So Spotlight, Finder,
  and `.metadata_never_index` are not the fix: `mds` holds the volume root
  open on every mount (even with indexing off) and releases it at unmount.
- On that host, only the attach-time probes (`hfs.util`, `fsck_hfs`,
  `mount_hfs`, `diskarbitrationd`) open the device, all before the copy.
  Nothing opens it near the detach, and 200 sequential builds passed.
- Other projects on hosted runners blame XProtect for the same error
  family ([actions/runner-images#7522](https://github.com/actions/runner-images/issues/7522)),
  unconfirmed.

`packaging/macos/dmg-build.py` now lists every process holding the image's
devices or volume (root `lsof`) on each failed detach attempt. On the next
occurrence, read that listing from the job log, then fix the holder.
