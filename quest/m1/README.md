# m1: after headless MoQ Studio ships

## Goal

High-density GPU compositing and export performance, deeper mechanical
verification (`klaw` state-machine proofs, `proptest` suites, real-browser
Playwright deploy smoke tests) held until headless `m0` ships and runs real
multi-guest shows end-to-end.

## Plan

`m1` holds:

- GPU export pipeline optimization and 10+ source frame-time/copy/submit
  benchmarking in `moq-studio` (`perf/`; direct planar compositing in
  `moq-scene` is complete).
- Heavy verification suites remain split out of `m0` on 2026-12-30 so `m0`
  ships cleanly without blocking on 5-way `Required` chains or Nix Chromium
  infrastructure. The klaw and proptest suite landed in PR #634, and the
  browser smoke deploy gate landed in PR #633, which PR #667 extended to encoded
  MoQ preview playback.
- Upstream transport cleanup (`adopt-moq-tokio-ws-upgrade.md`, waiting on
  [moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068)) to replace
  `moq-studio/src/api.rs`'s hand-rolled HTTP/1.1 WebSocket-to-MoQ upgrade glue.

Refined 2027-01-01 with the maintainer (35-hour PR audit `/quest-plan`):

- **Mixer benchmark cleanup (`#638`, `#663`):** ✅ keep the benchmark for
  `m1/perf`, but collapse `src/summary.rs` (228 LOC), gate `ExportMetrics` out
  of production builds, fix `block_on` / `sleep`-corrupted `encoder_load` and
  the broken `#[swole::bench]` outer loop, and shrink/generate the 238 KB MP4
  fixture in
  [cleanup-mixer-benchmark](/quest/m1/perf/cleanup-mixer-benchmark.md)
  (rejected: reverting `#638`/`#663` completely; keeping the structure and only
  fixing timing bugs).
- **Verification & browser smoke tightening (`#633`, `#668`, `#669`):** ✅
  rework `guests/test/model.rs` (restoring `.audit()`), `outputs/test/model.rs`,
  and `conditional_commands_are_atomic` (16 -> 1 `Engine`); prune tautologies,
  `previewRoute`, `--isolate` (rewriting `media.test.ts` with constructor
  injection to keep `Session`/`Player` coverage), and `happy-dom`; gate
  `unshare -Urn` cleanly on developer hosts while failing closed in CI in
  [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md);
  and slim `smokeShell`, `join.yml`, `sh/smoke-web.sh`, and `js/studio/smoke.ts`
  in
  [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md)
  (rejected: keeping `happy-dom` and hard-failing `unshare -Urn` in default
  `test-rust`; only reworking `guests/test/model.rs` and slimming `smokeShell`).

Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.
