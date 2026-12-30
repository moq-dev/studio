# m1: after headless MoQ Studio ships

## Goal

High-density GPU compositing and export performance, deeper mechanical
verification (`klaw` state-machine proofs, `proptest` suites, real-browser
Playwright deploy smoke tests), and structural cleanup (`engine.rs`
decomposition) held until headless `m0` ships and runs real multi-guest shows
end-to-end.

## Plan

`m1` holds:

- GPU export pipeline optimization in `moq-studio` (`perf/`; direct planar
  compositing in `moq-scene` is complete).
- Heavy verification suites (`klaw-models-and-property-proofs.md`,
  `browser-smoke-deploy-gate.md`) split out of `m0` on 2026-12-30 so `m0`
  ships cleanly without blocking on 5-way `Required` chains or Nix Chromium
  infrastructure.
- Post-`m0` decomposition of `rs/moq-studio/src/engine.rs`
  (`split-engine-monolith.md`) sequenced after `m0`'s engine fixes finish so
  structural file moves do not collide with live bug-fix PRs.

Desktop-only `m1` work (Apple signing renewal, macOS virtual camera bring-up,
and zero-copy virtual camera sinks) was retired on 2026-12-27 with the
headless mixer pivot.
