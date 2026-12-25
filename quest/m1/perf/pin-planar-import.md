# [XS] moq-video's direct planar GPU import and shared completion are pinned

## Goal

The `moq` submodule includes `moq-video`'s direct planar GPU import API and
shared GPU completion tracker so `moq-scene` can bind decoded/captured planes
directly without per-source RGBA render passes, submits, or completion threads.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ split upstream
`moq-video` planar import and batched export into two independent upstream
issues and pin quests so both land and adopt in parallel (rejected: one
combined `moq-video` v2 issue/pin quest).

Advance the `moq` submodule via `just upgrade-moq` in its own PR once
[moq-dev/moq#13819](https://github.com/moq-dev/moq/issues/13819) lands on
`moq`'s `main`, refreshing `Cargo.lock` and fixing any breaking API adjustments
needed to keep `just ci` green.

## Waiting

- moq-dev/moq: [Direct planar GPU import and shared completion](https://github.com/moq-dev/moq/issues/13819) lands on moq's `main`. Check that the issue is closed and merged on `main`.
