# [S] Nightly passes on main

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
| Software render, `just render-sw` | red 11-26 to 11-30 (5/5) | the control journey typed into the web page field a no-CEF build disables; fixed by [moq-dev/studio#347](https://github.com/moq-dev/studio/pull/347) |
| Software render, `just render-sw` | red since 12-04 | `the_program_records_without_a_relay` asserted the pre-token recording name after [moq-dev/studio#325](https://github.com/moq-dev/studio/pull/325); fixed by [moq-dev/studio#347](https://github.com/moq-dev/studio/pull/347) |
| Software render, `just shots` | red 11-23 to 11-25 (3/3), masked since | the mods shots test, split per show so each finishes well inside the CI timeout |
| macOS app, Bundle (x86_64) | red once, 11-27 | the disk image's device stayed busy at detach (`couldn't eject`, holder unknown); the Intel leg was dropped in [moq-dev/studio#346](https://github.com/moq-dev/studio/pull/346), 200 sequential arm64 builds passed, and a failed detach now lists the holder ([moq-dev/studio#349](https://github.com/moq-dev/studio/pull/349)) |
| Flatpak, Bundle (aarch64) | red 12-05 and 12-06 | fat LTO's link exhausted the runner's memory; fixed with thin LTO in [moq-dev/studio#356](https://github.com/moq-dev/studio/pull/356) |
| v4l2loopback, macOS `just ci`, Windows build, Flatpak (x86_64), macOS app (arm64) | green | none |

The Windows build job passed every run, so it does not overlap
[Studio on Windows](/quest/m0/app-windows.md), which runs the studio on
real hardware.

## Related

- [A shots test's process exits cleanly under load](https://github.com/moq-dev/studio/pull/329), landed - a crash after a pass that would turn red the same `just shots` step
