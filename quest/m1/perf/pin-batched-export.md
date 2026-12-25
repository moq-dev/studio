# [XS] moq-video's batched Exporter, GPU-side timeline signaling, and pooled Readback are pinned

## Goal

The `moq` submodule includes `moq-video`'s caller-encoder batched `Exporter`,
GPU-side Vulkan timeline signaling, single-pass NV12 conversion, and pooled
`Readback` buffer reuse.

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ split upstream
`moq-video` planar import and batched export into two independent upstream
issues and pin quests so both land and adopt in parallel (rejected: one
combined `moq-video` v2 issue/pin quest).

Advance the `moq` submodule via `just upgrade-moq` in its own PR once
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) lands on
`moq`'s `main`, refreshing `Cargo.lock` and fixing any breaking API adjustments
needed to keep `just ci` green.

## Waiting

- moq-dev/moq: [Batched Exporter, GPU-side timeline signaling, and single-pass NV12 export](https://github.com/moq-dev/moq/issues/13820) lands on moq's `main`. Check that the issue is closed and merged on `main`.
