# [S] Alert per Nightly suite and scope manual batches

## Goal

Each [Nightly](/.github/workflows/nightly.yml) suite raises its own alert
in batch mode. A failure opens or updates that suite's incident. Only a
later passing batch of the same suite resolves it, even if another suite
fails. Skips, cancellations, measurements and releases leave incidents alone.

An input-less dispatch on `main` uses the same path filters and checkpoints
as the daily schedule. It cancels itself when nothing changed. Keep
`measure=all` and named measurements unscoped.

## Plan

The maintainer chose per-suite alerts on 2026-12-01 in the
[cross-repository release model](https://github.com/kixel-ai/quest/pull/1154).
Both goals need Quest support first. Until then, [Alert](/.github/workflows/alert.yml)
reports failures for the whole run and a blank dispatch runs every suite
without recording checkpoints.

Pin the shared workflows once both features land. Verify independent
failure and recovery with a test receiver and confirm an unchanged manual
batch cancels after a single-suite change. Update [CONTRIBUTING.md](/CONTRIBUTING.md).

## Waiting

- kixel-ai/quest: [#2787](https://github.com/kixel-ai/quest/issues/2787).
  Check that a released `ci-alert.yml` and its receiver support per-suite
  keys and resolution, and that `batch.yml` supports path-scoped input-less
  dispatches on `main`.
