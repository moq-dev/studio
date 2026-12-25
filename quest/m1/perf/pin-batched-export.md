# [XS] moq-video's batched Exporter and GPU-side timeline signaling are pinned

## Goal

The `moq` submodule includes `moq-video`'s staged command-buffer `Exporter`
API (plus the matching staged command-buffer path on `Readback` planned in
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820)) for a single
work-carrying caller `queue.submit()` and GPU-side Vulkan timeline semaphore
signaling. (Separate CPU readback buffer reuse, `readback::Pending::wait_into`,
already landed in [moq-dev/moq#13957](https://github.com/moq-dev/moq/pull/13957)
and is carried by [Pin current moq](/quest/m0/pin-moq.md).)

## Plan

Decided 2026-12-24 with the maintainer (`/quest-plan`): ✅ split upstream
`moq-video` planar import and batched export into independent upstream issues
and pin quests (rejected: one combined `moq-video` v2 issue/pin quest).
Updated 2026-12-25 (per [moq-dev/studio#424](https://github.com/moq-dev/studio/issues/424)):
reusable CPU `Readback` (`readback::Pending::wait_into`) already landed in
[moq-dev/moq#13957](https://github.com/moq-dev/moq/pull/13957) (carried by
[Pin current moq](/quest/m0/pin-moq.md)), and upstream
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) settled on a
staged command-buffer API + GPU-side Vulkan timeline signaling (dropping
`Exporter::encode_into(&mut CommandEncoder)`, single-pass Metal/Vulkan NV12
export, and `LoadOp::DontCare`).

Advance the `moq` submodule via `just upgrade-moq` in its own PR once
[moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820) lands on
`moq`'s `main`, refreshing `Cargo.lock` and fixing any breaking API adjustments
needed to keep `just ci` green.

## Waiting

- moq-dev/moq: [Batched GPU export and Vulkan GPU timeline signaling](https://github.com/moq-dev/moq/issues/13820) lands on moq's `main`. Check that the issue is closed and merged on `main`.
