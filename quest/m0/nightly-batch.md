# [S] Nightly runs as a 6-hourly batch and releases ship only nightly-green commits

## Goal

Studio adopts kixel-ai/quest's shared nightly batch and nightly-green check:

- `.github/workflows/nightly.yml` is studio's one nightly entry workflow. It
  runs every 6 hours. Its batch step cancels its own run when the newest
  scheduled run that tested something already tested the current `main`
  commit. Otherwise it writes the batch range to the job summary and runs
  every suite on that commit.
- Every release path publishes only a `main` commit that is nightly-green.
  Today that is one path: `release.yml`, run by `workflow_dispatch`, which
  builds, tags `v<version>`, and publishes the commit it is dispatched on. A
  dispatch on a commit that is not nightly-green fails before it builds
  anything. If a release-plz, tag, cron-cut, or `release`-branch promotion
  path is added later, it gates the same way.

## Plan

Decided 2026-11-30 (maintainer, `/quest-plan` of the cross-repo CI plan in
kixel-ai/dotfiles and
[kixel-ai/quest#1150](https://github.com/kixel-ai/quest/pull/1150)):

- ✅ Every repository moves to the 6 h cadence now, red nightlies included
  (rejected: moving only once its nightly is green; waiting for Kixel Quest
  to coalesce runs itself).
- ✅ A red nightly blocks releases until it is fixed, and there is no
  quarantine list. Every red scheduled workflow or job is fixed or
  deliberately removed.
- ✅ Every release path ships only a nightly-green `main` commit.

What exists here: `nightly.yml` is already the only scheduled workflow
(daily cron `37 6 * * *`). It runs its own jobs inline and calls
`flatpak.yml` and `macos.yml` as reusable workflows, so no other suite needs
folding in. Use the shared pieces as kixel-ai/quest's
`quest/m0/ci/nightly-batch.md` ships them, and pin them by SHA like the
repository's other actions. Change the schedule to every 6 h. Set
concurrency to one group on `main` with `cancel-in-progress: false`, so a
pending run is replaced by the newest one rather than cancelling one that
is running. Grant `actions: write` only to the batch job, which needs it to
cancel its own run. Every other job keeps read access. `workflow_dispatch`
stays for measurement runs, which do not count as tested.

In `release.yml`, run the nightly-green check on `github.sha` as the first
job, and make `flatpak`, `macos`, and `publish` need it.

Until [Nightly passes on main](/quest/m0/nightly-green/README.md) closes,
the gate blocks every release. That block is the decided behavior.

Verify on the real surface: a second scheduled run with `main` unchanged
cancels itself, and a release dispatched on a commit that is not
nightly-green fails at the gate. Update `CONTRIBUTING.md` or `README.md`
wherever they describe when Nightly runs or how a release is cut.

## Waiting

- kixel-ai/quest: `quest/m0/ci/nightly-batch.md` lands. Check: it is deleted
  on kixel-ai/quest's `main`.

## Related

- [Nightly passes on main](/quest/m0/nightly-green/README.md) - the red jobs this gate holds releases behind
