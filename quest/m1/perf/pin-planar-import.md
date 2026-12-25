# [XS] moq-video's direct planar GPU import and shared completion are pinned

## Goal

The `moq` submodule includes `moq-video`'s direct planar GPU import API
(`render::{Importer, Imported, Upload, Conversion, Keepalive}`) and shared GPU
completion tracker (`Importer::retain`) so `moq-scene` can bind
decoded/captured planes directly without per-source RGBA render passes,
submits, or completion threads.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ split upstream
`moq-video` planar import and batched export into two independent upstream
issues and pin quests so both land and adopt in parallel (rejected: one
combined `moq-video` v2 issue/pin quest).

Upstream [moq-dev/moq#13819](https://github.com/moq-dev/moq/issues/13819) has
merged on `moq`'s `main` via
[moq-dev/moq#13961](https://github.com/moq-dev/moq/pull/13961)
([4484fc0527](https://github.com/moq-dev/moq/commit/4484fc0527)), exposing
`render::{Importer, Imported, Upload, Conversion, Keepalive}` and
`Importer::retain` (per [moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)).
Wait for [Pin current moq](/quest/m0/pin-moq.md) first so two `just upgrade-moq`
PRs do not race; if `pin-moq` already pins at or past `4484fc0527`, verify
`moq-video` exposes `render::Importer` and retire this quest, otherwise advance
via `just upgrade-moq` and keep `just ci` green.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - advances the overdue `moq` submodule first so the two bumps do not race
