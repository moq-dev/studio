# m1: performance, telemetry, control plane, cloud deployment, and failover

## Goal

Advance headless MoQ Studio from a verified `m0` single-show mixer into the
production-grade, high-density, agent-native system in `VISION.md`:

- **GPU & latency performance (`perf/`):** single-submit GPU export, lazy
  source pulls, non-blocking GPU-completion + submit-count live telemetry,
  clean 10+ source benchmarking, and a sub-200 ms glass-to-glass latency
  harness.
- **Multiplayer & AI co-director control plane (`control-plane/`):** atomic
  multi-op batch edits, machine-readable OpenAPI schema, and conflict-safe CAS
  + actor-attributed linear undo.
- **Production resilience & packaging:** hitless active-active multi-relay
  program failover and reproducible Nix OCI cloud container images.
- **Upstream `moq` `0.24` media pins (`media-quality/`) & low-priority
  hygiene:** HDR tone-mapping, MP4 rotation, `moq-tokio`
  WebSocket upgrade adoption, and test/smoke-shell tightening.

## Plan

`m1` holds:

- **Performance & telemetry (`perf/`):**
  - [cleanup-mixer-benchmark](/quest/m1/perf/cleanup-mixer-benchmark.md),
    [pin-batched-export](/quest/m1/perf/pin-batched-export.md) (waiting on
    [moq-dev/moq#13820](https://github.com/moq-dev/moq/issues/13820)), and
    [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)
    (direct planar compositing in `moq-scene` is complete).
  - [lazy-source-pulls](/quest/m1/perf/lazy-source-pulls.md),
    [live-gpu-health-telemetry](/quest/m1/perf/live-gpu-health-telemetry.md),
    and
    [glass-to-glass-latency-harness](/quest/m1/perf/glass-to-glass-latency-harness.md).
- **Multiplayer & AI co-director control plane (`control-plane/`):**
  - [atomic-batch-edits](/quest/m1/control-plane/atomic-batch-edits.md),
    [openapi-schema](/quest/m1/control-plane/openapi-schema.md), and
    [multiplayer-cas-and-actor-undo](/quest/m1/control-plane/multiplayer-cas-and-actor-undo.md).
- **Resilience & cloud deployment:**
  - [multi-relay-failover](/quest/m1/multi-relay-failover.md) (repeatable
    `--relay` active-active publication via `Allocator::lowest`) and
    [cloud-container-oci-image](/quest/m1/cloud-container-oci-image.md)
    (reproducible Nix `dockerTools.buildLayeredImage` + Lavapipe smoke check).
- **Upstream `moq` `0.24` media-quality pins (`media-quality/`):**
  - [pin-hdr-tonemapping](/quest/m1/media-quality/pin-hdr-tonemapping.md)
    (waiting on [moq-dev/moq#14157](https://github.com/moq-dev/moq/issues/14157))
    and [pin-mp4-rotation](/quest/m1/media-quality/pin-mp4-rotation.md)
    (waiting on [moq-dev/moq#13160](https://github.com/moq-dev/moq/issues/13160)).
- **Verification & transport hygiene (low priority behind perf/vision work):**
  - Heavy verification suites split out of `m0` on 2026-12-30 landed in PR
    `#634` (`klaw`/`proptest`) and PR `#633`/`#667` (Playwright deploy gate);
    follow-up tightening lives in
    [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md)
    and
    [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md).
  - [adopt-moq-tokio-ws-upgrade](/quest/m1/adopt-moq-tokio-ws-upgrade.md)
    (waiting on [moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068))
    replaces `moq-studio/src/api.rs`'s hand-rolled HTTP/1.1 WebSocket-to-MoQ
    upgrade glue.

Refined 2027-01-01 with the maintainer (35-hour PR audit `/quest-plan`):

- **Mixer benchmark cleanup (`#638`, `#663`):** ✅ keep the benchmark for
  `m1/perf`, collapsing `src/summary.rs` (228 LOC), gating `ExportMetrics` out
  of production builds, fixing `block_on` / `sleep`-corrupted `encoder_load`
  and the broken `#[swole::bench]` outer loop, and shrinking/generating the
  238 KB MP4 fixture in
  [cleanup-mixer-benchmark](/quest/m1/perf/cleanup-mixer-benchmark.md)
  (rejected: reverting `#638`/`#663` completely; keeping the structure and only
  fixing timing bugs).
- **Verification & browser smoke tightening (`#633`, `#668`, `#669`):** ✅
  rework `guests/test/model.rs` (restoring `.audit()`), `outputs/test/model.rs`,
  and `conditional_commands_are_atomic` (16 -> 1 `Engine`); prune tautologies,
  `previewRoute`, `--isolate`, and `happy-dom`; gate `unshare -Urn` cleanly on
  developer hosts while failing closed in CI in
  [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md);
  and slim `smokeShell`, `join.yml`, `sh/smoke-web.sh`, and `js/studio/smoke.ts`
  in
  [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md)
  (rejected: keeping `happy-dom` and hard-failing `unshare -Urn` in default
  `test-rust`; only reworking `guests/test/model.rs` and slimming `smokeShell`).

Refined 2027-01-01 with the maintainer (backlog vision audit `/quest-plan`):

- **Scope `m1` North Star gaps into ready quests:** ✅ add
  [lazy-source-pulls](/quest/m1/perf/lazy-source-pulls.md),
  [live-gpu-health-telemetry](/quest/m1/perf/live-gpu-health-telemetry.md)
  (pre-1.0 clean replacement of CPU `frame_time_us` with non-blocking GPU
  completion + `submit_count`),
  [glass-to-glass-latency-harness](/quest/m1/perf/glass-to-glass-latency-harness.md),
  [atomic-batch-edits](/quest/m1/control-plane/atomic-batch-edits.md),
  [openapi-schema](/quest/m1/control-plane/openapi-schema.md),
  [multiplayer-cas-and-actor-undo](/quest/m1/control-plane/multiplayer-cas-and-actor-undo.md)
  (linear `History` + `expected_revision` on undo/redo + optional `actor`),
  [multi-relay-failover](/quest/m1/multi-relay-failover.md) (repeatable
  `--relay` active-active publication via `Allocator::lowest`, `--room` pinned
  to primary), and
  [cloud-container-oci-image](/quest/m1/cloud-container-oci-image.md) (Nix
  `dockerTools.buildLayeredImage` + Lavapipe smoke check).
- **Reshape existing `m1` quests & keep low-priority hygiene:** ✅ refresh
  [single-submit-export-pipeline](/quest/m1/perf/single-submit-export-pipeline.md)
  (removing stale `Scaler::encode_into`/`BindGroup` TODOs already landed in
  `scale.rs:398-430`), resize
  [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md)
  to `[M]`, move `moq` `0.24` waits into `m1/media-quality/`, and keep
  [adopt-moq-tokio-ws-upgrade](/quest/m1/adopt-moq-tokio-ws-upgrade.md) and
  [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md)
  in `m1` behind perf/vision work (rejected: dropping either hygiene quest;
  moving them to `m2`).

Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.

## Related

- [m0](/quest/m0/README.md) - headless MoQ Studio baseline
- [m2](/quest/m2/README.md) - post-`m1` broadcast superpowers (simultaneous 16:9+9:16 and client-side WebGPU stage rendering)
