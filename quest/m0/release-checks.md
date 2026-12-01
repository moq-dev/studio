# [M] Every studio release runs its release checks first

## Goal

Nothing ships until studio's release checks pass on the exact commit that
ships. The release checks are one reusable workflow that this repository
owns, `.github/workflows/release-checks.yml`: its nightly suites minus
interop and weekly-only suites.

- Each suite is its own reusable workflow. Today those are software render,
  v4l2loopback, macOS `just ci`, the Windows build, Flatpak, and the macOS
  app. `release-checks.yml` calls each of them, and so does the
  [nightly entry](/quest/m0/nightly-batch.md), so a suite is defined once
  and batches alert per suite.
- Studio's one release path today is a direct cut: `release.yml`, run by
  `workflow_dispatch`, which tags `v<version>` and publishes the commit it
  is dispatched on. It calls `release-checks.yml` on that commit and
  publishes only when the call passes.

## Plan

Decided 2026-12-01 (maintainer, the cross-repo release model in
[kixel-ai/quest#1154](https://github.com/kixel-ai/quest/pull/1154),
`quest/m0/ci/release-candidate-checks.md`), superseding the 2026-11-30
choice that every release path publishes only a nightly-green `main`
commit:

- ✅ Every release candidate runs the repository's release checks on itself
  before it ships or lands (rejected: releasing only a commit a scheduled
  batch found green).
- ✅ The release checks are one reusable `release-checks.yml` this
  repository owns: its nightly suites minus interop and weekly-only suites.
- ✅ A direct cut (cron, tag, or dispatch publish) calls `release-checks.yml`
  on the commit it publishes, before publishing. A release pull request is
  built alone by the merge queue, which runs `release-checks.yml` on that
  candidate ("run the nightly after hitting the merge button"). Studio has no
  release pull requests yet; see
  [release pull requests](/quest/m0/release-pr-patterns.md).
- ✅ Weekly suites are signal only. Interop is never a release gate.
- ✅ Aim the release checks at about 20 minutes, without a hard limit.
  [Fast release checks](/quest/m0/release-checks-fast.md) owns that work.

Do not build twice. `release.yml` already calls `flatpak.yml` and
`macos.yml` for the artifacts it publishes. When `release-checks.yml` runs
those same suites, `release.yml` publishes their artifacts (the macOS Sign
job reads the unsigned bundle's artifact as it does now) rather than
calling them a second time. A red release check fails the dispatch before
the Publish job, whose `release` environment holds the only write token.

Start with the release checks equal to today's Nightly jobs. Moving a suite
to `weekly`, which takes it out of the release checks, drops it from the
release gate. That is the maintainer's call; ask with measured times
(see the fast quest).

Verify on the real surface: dispatch `release.yml` from a branch whose copy
of one suite fails, and confirm the run stops before Publish. The `release`
environment admits protected branches only, so a branch dispatch can never
publish. Update
`CONTRIBUTING.md` or `README.md` where they describe how a release is cut.

## Related

- [Nightly runs as a 6-hourly batch](/quest/m0/nightly-batch.md) - calls the same suites as signal
- [Nightly passes on main](/quest/m0/nightly-green/README.md) - the red suites this gate holds releases behind
