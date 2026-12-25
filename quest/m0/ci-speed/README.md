# [S] Speed up Studio CI and releases 4x-8x

## Goal

Cut `moq-dev/studio` CI and release compute 4x-8x across
[`.github/workflows/nightly.yml`](/.github/workflows/nightly.yml),
[`.github/workflows/release.yml`](/.github/workflows/release.yml),
[`.github/workflows/queue.yml`](/.github/workflows/queue.yml), and
[`.github/workflows/join.yml`](/.github/workflows/join.yml) on warm caches,
without adopting third-party hosted runners (Blacksmith/Depot) or weakening the
shipped-artifact supply-chain boundary.

This README's own work runs after all children land: dispatch a warm nightly
run (`nightly.yml`), a release dry run (`release.yml` with `dry_run=true`), and
a `join.yml` build, inspect the newest warm `queue.yml` run, and record observed
before/after wall times and job-minutes against the 2026-12-24 30-day baseline
(`nightly.yml` 42.5m wall / 168.3 job-min; `release.yml` dry run 42.5-48.2m wall
/ 218-220 job-min; `queue.yml` 4.7m warm / 6.8m med; `join.yml` 6.1m med).

Non-goals: duplicating self-hosted `public-async` runner migration
([#395](https://github.com/moq-dev/studio/issues/395)), Rust compile-CPU work
([#388](https://github.com/moq-dev/studio/issues/388)), or cross-repo changes
in `kixel-ai/dotfiles`, `kixel-ai/quest`, or `moq-dev/moq`.

## Plan

Once every child quest under `/quest/m0/ci-speed/` has merged:

1. Dispatch `nightly.yml` twice if needed so OIDC R2 `mbx-public` and
   `nix.kixel.quest` caches are warm (using its all-suite `measure` input once
   [nightly-batch](/quest/m0/nightly-batch.md) has landed, so an unchanged
   commit neither cancels nor skips suites), then dispatch `release.yml` with
   `dry_run=true` and `join.yml`.
2. Verify every suite passes, shipped-release mode (`release.yml` with
   `dry_run=false`, checked by workflow inspection) keeps `macos.yml` and
   `flatpak.yml` strictly `contents: read` with `mbx` off, and `actionlint`
   plus `zizmor --offline .github` are clean.
3. Record the warm before/after job table in the PR `## Validation` section and
   delete this README to close [#411](https://github.com/moq-dev/studio/issues/411).

## Closes

- [#411](https://github.com/moq-dev/studio/issues/411)

## Related

- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - self-hosted runner classes, Quest remote task cache, and `render-sw` / `shots` sharding
- [Nightly runs as a daily batch, scoped to what changed](/quest/m0/nightly-batch.md) - skips unchanged nightly commits (~28-44% of runs)
- [#395](https://github.com/moq-dev/studio/issues/395) - moves `software-render.yml` onto self-hosted `public-async` on `azure-x64`
- [#388](https://github.com/moq-dev/studio/issues/388) - Rust compile-CPU reductions (`panic=abort`, erased spawn/collections, `serde`/`usage-derive`)
