# [S] Speed up Studio CI and releases 4x-8x

## Goal

Cut `moq-dev/studio` CI and release compute 4x-8x across
[`.github/workflows/nightly.yml`](/.github/workflows/nightly.yml),
[`.github/workflows/release.yml`](/.github/workflows/release.yml),
[`.github/workflows/queue.yml`](/.github/workflows/queue.yml), and
[`.github/workflows/join.yml`](/.github/workflows/join.yml) on warm caches,
without adopting third-party hosted runners (Blacksmith/Depot) or weakening the
shipped-artifact supply-chain boundary.

Every child quest has landed. What remains is the warm measurement: compare
wall times and job-minutes against the 2026-12-24 30-day baseline (`nightly.yml`
42.5m wall / 168.3 job-min; `release.yml` dry run 42.5-48.2m wall / 218-220
job-min; `queue.yml` 4.7m warm / 6.8m med; `join.yml` 6.1m med).

Non-goals: duplicating self-hosted `public-async` runner migration
([#395](https://github.com/moq-dev/studio/issues/395)), Rust compile-CPU work
([#388](https://github.com/moq-dev/studio/issues/388)), or cross-repo changes
in `kixel-ai/dotfiles`, `kixel-ai/quest`, or `moq-dev/moq`.

## Plan

Measured cold on 2026-12-27 at
[74b1a37](https://github.com/moq-dev/studio/commit/74b1a37), with every suite
passing: [Nightly](https://github.com/moq-dev/studio/actions/runs/52073311996)
31.9m wall / 159.2 job-min, and a
[release dry run](https://github.com/moq-dev/studio/actions/runs/52073480259)
36.9m wall / 178.3 job-min. Two were already warm and need no new run:
[`queue.yml`](https://github.com/moq-dev/studio/actions/runs/52072003021) 1.4m
wall / 1.4 job-min, and
[`join.yml`](https://github.com/moq-dev/studio/actions/runs/52058872616) 0.9m
wall with its deploy.

Kixel Quest lets only `push` and `schedule` runs on `main` write `mbx-public`.
A dispatched run reads it, so dispatching Nightly twice warms nothing.

1. Check that scheduled runs of [Nightly](/.github/workflows/nightly.yml) on
   `main` since 2026-12-27 07:00 UTC filled the cache for every cached suite. A
   batch skips unchanged suites, so this can take several runs. In each, the
   `Check the mbx cache` step says `effective read-write` and the `mbx[cache]`
   lines show uploads or hits.
2. Dispatch `nightly.yml` with `measure=all` and `release.yml` with
   `dry_run=true` on `main`. Every suite must pass. Record each suite's hits
   against its compiles not looked up, and measure again after the next
   scheduled fill if `moq`, `Cargo.lock` or the toolchain changed since the last.
3. Record the warm before/after job table in the PR `## Validation` section.
   If a suite misses 4x, name what its remaining time is spent on and ask the
   maintainer whether to accept it or plan more work.
4. Recheck that `actionlint` and `zizmor --offline .github` are clean, and that
   what a release ships (`macos.yml`, `flatpak.yml`, `windows.yml`) still has
   only `contents: read` and no `mbx`. Then delete this README to close
   [#411](https://github.com/moq-dev/studio/issues/411).

## Scheduled

- 2026-12-28 - the first scheduled Nightly since the caches were wired must fill them

## Closes

- [#411](https://github.com/moq-dev/studio/issues/411)

## Related

- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - self-hosted runner classes, Quest remote task cache, and `render-sw` / `shots` sharding
- [Nightly suite alerts and manual batches](/quest/m0/nightly-batch.md) - keep measurements independent of batch selection and alerts
- [#395](https://github.com/moq-dev/studio/issues/395) - moves `software-render.yml` onto self-hosted `public-async` on `azure-x64`
- [#388](https://github.com/moq-dev/studio/issues/388) - Rust compile-CPU reductions (`panic=abort`, erased spawn/collections, `serde`/`usage-derive`)
