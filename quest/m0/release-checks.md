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
  and batches alert per suite. `release-checks.yml` also takes
  `workflow_dispatch`, so Kixel Quest's merge queue can run it on a
  release pull request's candidate ref.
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

Where the artifacts build: `release.yml` calls `release-checks.yml` and,
beside it, `macos.yml` with `sign: true`, which builds the fat-LTO macOS
bundle, signs and notarizes it, and uploads the disk image. The shipped
macOS artifact is never built inside the checks, so the checks finish on
their own and a release dispatch waits for both. Until
[fast release checks](/quest/m0/release-checks-fast.md) moves the checks'
macOS app suite to a dev-profile bundle, a release dispatch runs two
`macos.yml` calls at once, which costs runner time but no wall time.
The Flatpak suite's bundles are the shipped Flatpaks, so `release.yml`
publishes the artifacts `release-checks.yml`'s Flatpak call uploads
rather than calling `flatpak.yml` a second time. Publish `needs` both the
`release-checks.yml` call and the macOS release call. Its `release`
environment holds the only write token. Before `gh release create`, it
checks that every expected asset is present (each Flatpak bundle and each
macOS disk image) and fails otherwise, so a skipped or cached job can
never publish a partial release.

Two calls of one workflow in one run must not collide. Give each suite
workflow a `mode` input and put it in its concurrency group key:
`release-checks.yml` passes `release`, and `release.yml`'s direct
`macos.yml` call passes `ship`, a mode only `macos.yml` accepts. Runs from
a suite's own `pull_request` or `workflow_dispatch` trigger have no mode
and keep today's key. `macos.yml` also puts the mode in its unsigned
artifact names unless it is `ship`, so the check call uploads
`unsigned-macos-release-<arch>` and Sign still reads the ship call's
`unsigned-macos-<arch>`. [The batch quest](/quest/m0/nightly-batch.md)
adds the `batch` and `measure` modes.

Start with the release checks equal to today's Nightly jobs. Moving a suite
to `weekly`, which takes it out of the release checks, drops it from the
release gate. That is the maintainer's call; ask with measured times
(see the fast quest).

Verify on the real surface that a failing check, not the `release`
environment, is what stops Publish. The environment rejects an unprotected
branch, and Sign and Publish both use it, so a branch dispatch that stops
before Publish proves nothing on its own. Give `release.yml` a `dry_run`
input that makes the `ship` call without `sign` and swaps Publish for a
stub job with the same `needs`, no environment, and read-only permissions.
In a dry run the ship call uploads its unsigned images under the signed
images' names (`macos-<arch>`), so the stub runs Publish's exact download
step and asset check, then stops before any write. Then, from a branch
the environment does not admit (check its rules with
`gh api repos/moq-dev/studio/environments/release`):

- Dispatch a dry run with one suite made to fail. The stub's conclusion in
  the run's jobs (`gh api .../actions/runs/<id>/jobs`) must be `skipped`.
- Dispatch a dry run with every suite passing. The stub must pass, which
  shows the graph lets a green candidate through to Publish. While
  [the control journey](/quest/m0/nightly-green/control-web-field.md) or
  [the mods shots test](/quest/m0/nightly-green/shots-mod-timeout.md)
  still fails on `main`, stub Software render on that branch too.

Keep Publish and the stub on one `needs` list (a YAML anchor), so the stub
cannot pass while Publish skips a dependency.

Update `CONTRIBUTING.md`, `README.md`, and
`quest/m0/packaging/README.md` where they describe how a release is cut,
so new artifacts (such as a Windows installer) go through the checks and
Publish's asset list.

## Related

- [Nightly runs as a 6-hourly batch](/quest/m0/nightly-batch.md) - calls the same suites as signal
- [Nightly passes on main](/quest/m0/nightly-green/README.md) - the red suites this gate holds releases behind
