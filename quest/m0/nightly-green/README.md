# Nightly passes on main

## Goal

Every scheduled run of studio's Nightly (`.github/workflows/nightly.yml`) on
`main` passes, so a red run means a new break. Every red job is either fixed
at its root cause or deliberately removed. Retries, quarantine lists, and
looser timeouts are out.

This README's own work: once every child has merged, run every Nightly
suite on `main` and confirm that each passes. Today that is
`gh workflow run nightly.yml --ref main`. Once
[the batch quest](/quest/m0/nightly-batch.md) lands, an input-less dispatch
is a scoped batch that may run nothing, so dispatch a measurement run
(its `measure` input) that runs every suite instead. Any new failure gets its own child here before this epic closes.
No full `just shots` step has run on CI since 2026-11-22. The step failed
on the test timeout below from 2026-11-23 to 11-25, and the control journey has stopped
the job before it since 2026-11-26.

## Plan

Decided 2026-11-30 by the maintainer, in a cross-repo CI planning session in
kixel-ai/dotfiles: heavy suites will run on `main` every 6 h whenever `main`
changed (coalesced batches), and a red nightly task blocks releases until it
is fixed. There is no quarantine list.

Changed 2026-12-01 (maintainer, the cross-repo release model in
[kixel-ai/quest#1154](https://github.com/kixel-ai/quest/pull/1154)):
nightly batches are signal and alerts only, and
[the batch quest](/quest/m0/nightly-batch.md) owns the cadence. Once
[the release checks](/quest/m0/release-checks.md) land, each release will
run these same suites on its own candidate, so a release whose candidate
fails any of them will not ship. A red nightly will gate nothing by
itself.

Triage of the scheduled runs on `main` from 2026-11-23 to 2026-11-30 (8 of
8 red; the last green run was
[2026-11-22](https://github.com/moq-dev/studio/actions/runs/45035102924)), plus
later failures seen through 2026-12-06:

| Job | Result | Cause |
| --- | --- | --- |
| Software render, `just render-sw` | red 11-26 to 11-30 (5/5) | the control journey typed into the web page field a no-CEF build disables, and a recording-name assertion went stale; both fixed by [moq-dev/studio#347](https://github.com/moq-dev/studio/pull/347) |
| Software render, `just shots` | red 11-23 to 11-25 (3/3), masked since | [The mods shots test finishes well inside the CI timeout](/quest/m0/nightly-green/shots-mod-timeout.md) |
| macOS app, Bundle (x86_64) | red once, 11-27 | [The macOS disk image always detaches](/quest/m0/nightly-green/dmg-detach.md) |
| Flatpak, Bundle (aarch64) | red 12-05 and 12-06 | [The aarch64 Flatpak bundle compiles without being killed by SIGTERM](/quest/m0/nightly-green/flatpak-aarch64-sigterm.md) |
| v4l2loopback, macOS `just ci`, Windows build, Flatpak (x86_64), macOS app (arm64) | green | none |

The Windows build job passed every run, so it does not overlap
[the studio's checks on Windows](/quest/m0/windows-checks.md) or
[Studio on Windows](/quest/m0/app-windows.md), which run the studio on
real hardware.

## Related

- [A shots test's process exits cleanly under load](https://github.com/moq-dev/studio/pull/329), landed - a crash after a pass that would turn red the same `just shots` step
