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
  browser smoke deploy gate landed in PR #633. The encoded browser preview
  smoke remains tracked separately in `browser-moq-preview-smoke.md`.
- Upstream transport cleanup (`adopt-moq-tokio-ws-upgrade.md`, waiting on
  [moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068)) to replace
  `moq-studio/src/api.rs`'s hand-rolled HTTP/1.1 WebSocket-to-MoQ upgrade glue.

Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.
