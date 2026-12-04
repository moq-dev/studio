# [S] Nightly runs as a 6-hourly batch, scoped to what changed

## Goal

Studio adopts kixel-ai/quest's shared nightly batch step. Batches are signal
and alerts only. They find breakage after it lands and never gate a release;
[release checks](/quest/m0/release-checks.md) gate releases on the candidate
itself.

- `.github/workflows/nightly.yml` is studio's one nightly entry workflow,
  run every 6 hours. Its batch step cancels its own run when no `batch`
  suite's inputs changed since that suite's newest tested run and no
  weekly suite is due. A suite's newest tested run is the newest in which
  it concluded `success` or `failure`; cancelled, timed-out, and skipped
  runs do not count, so a suite a batch lost still runs next time. Otherwise it writes the batch range
  (`base..head` and its PR numbers) to the job summary.
- Each suite the entry workflow calls declares its inputs and a tier,
  `batch` or `weekly`. In a batch, a `batch` suite runs only when its
  inputs changed since the commit of its newest tested run. `weekly` suites
  run once a week whether or not `main` moved.
- Each suite raises its own alert in `batch` mode only. A failing suite
  opens or updates its own incident, and only a later passing batch run of
  that suite resolves it. Release, measurement, and pull request runs
  never open or resolve one.

## Plan

Decided 2026-11-30 (maintainer, `/quest-plan` of the cross-repo CI plan in
kixel-ai/dotfiles):

- ✅ Every repository moves to the 6 h cadence now, red nightlies included
  (rejected: moving only once its nightly is green; waiting for Kixel Quest
  to coalesce runs itself).
- ✅ A red nightly blocks releases until it is fixed, and there is no
  quarantine list. Every red scheduled workflow or job is fixed or
  deliberately removed. Since 2026-12-01 this is enforced through the
  release checks, which run the same suites on the candidate (below).

Decided 2026-12-01 (maintainer, the cross-repo release model in
[kixel-ai/quest#1154](https://github.com/kixel-ai/quest/pull/1154)),
superseding the 2026-11-30 choice that every release path publishes only a
nightly-green `main` commit:

- ✅ Nightly batches are signal and alerts only, scoped to their changed
  inputs in a `batch` or `weekly` tier, with alerts per suite (rejected:
  a nightly-green check that releases read, which would carry verdicts
  across commits). There is no nightly-green check, no newest-green cron
  cut, and no carrying of verdicts forward.
- ✅ Weekly suites are signal only. Interop is never a release gate.

Studio's suites, as [release checks](/quest/m0/release-checks.md) splits
them into reusable workflows: software render (`just render-sw` and
`just shots`), v4l2loopback, macOS `just ci`, the Windows build, Flatpak,
and the macOS app. All are `batch` tier. Studio has no interop suite and no
weekly-only suite today. Each suite's inputs follow Quest's path-pattern
rules, and always include its own workflow files and `nightly.yml`.
Use the shared step as kixel-ai/quest's `quest/m0/ci/nightly-batch.md`
ships it, pinned by SHA like the repository's other actions.

Concurrency, settled 2026-12-01 (maintainer, from review round 3 on
[moq-dev/studio#292](https://github.com/moq-dev/studio/pull/292)): batch
runs get their own group on `main` with `cancel-in-progress: false`. That
covers scheduled runs and input-less dispatches, which the shared step
counts as batches. A measurement dispatch is one that sets a `measure`
input; it runs every suite unscoped, or only the suites it names, and goes
in a separate group, so it can never replace a pending batch and leave its
commit untested. Only the batch job gets `actions: write`, which it needs
to cancel its own run. Every test job keeps read access.

The called workflows key concurrency too: `flatpak.yml` and `macos.yml`
group on `github.workflow` (the caller's name) and the ref, with
`cancel-in-progress: true`, so a measurement call from `nightly.yml` on
`main` would cancel a batch's running suite. `nightly.yml` passes the
suites' `mode` input ([release checks](/quest/m0/release-checks.md) adds
it) as `batch` or `measure`, which their group keys carry, so only calls
of the same mode replace each other.

Verify on the real surface: a second scheduled run with `main` unchanged
cancels itself, and a batch that touches only one suite's inputs runs only
that suite. Update `CONTRIBUTING.md` or `README.md` wherever they describe
when Nightly runs.

## Waiting

- kixel-ai/quest: `quest/m0/ci/nightly-batch.md` lands. Check: it is deleted
  on kixel-ai/quest's `main`.

## Required

- [Every studio release runs its release checks first](/quest/m0/release-checks.md) - splits the suites into the reusable workflows this entry calls

## Related

- [Nightly passes on main](/quest/m0/nightly-green/README.md) - the red jobs batches report
