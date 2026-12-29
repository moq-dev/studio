# Eliminate API, boundary, and state-contract misuse surfaces

## Goal

Eliminate high-leverage ways callers, scripts, AI agents, or future PRs can
misuse `moq-egress`, `moq-scene`, `moq-studio`, and `js/studio`—by replacing
prose warnings, unsafe defaults, silent no-ops, and runtime panics with
compile-time, parse-time, and fail-closed contracts before headless `m0` ships.

Non-goals: work already tracked by existing quests
([delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md),
[state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md),
[control-api-ws-rpc-and-errors](/quest/m0/control-api-ws-rpc-and-errors.md),
[live-controller-state-machine](/quest/m0/live-controller-state-machine.md),
[same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md),
[media-quality](/quest/m0/media-quality/README.md),
[ci-speed](/quest/m0/ci-speed/README.md), and
[m1/perf](/quest/m1/perf/README.md)), upstream `moq-dev/moq` changes, or
compatibility shims for unreleased pre-1.0 surfaces.

## Plan

Decided 2026-12-28 (afk, /quest-afk):

- **Split & milestone:** ✅ split the anti-misuse audit into six parallel,
  independently landable `[S]`/`[M]` quests under `quest/m0/anti-misuse/`
  covering egress dial policy & targets, local media & web path confinement,
  control API fail-closed inputs & auth tokens, `moq-scene` validated value
  types, `Collection` encapsulation & automatic versioning, and typed GPU
  frames & coupled audio bus—accepting breaking pre-1.0 API/CLI/schema
  changes per `VISION.md` (rejected: deferring breaking contract fixes to
  `m1`; bundling `moq-scene` value types and `Collection` encapsulation into
  one `[L]` quest; adding speculative quests for crate-internal `Sharing<K, E>`
  or `CommandResult` already in flight under PR `#596`).

## Related

- [m0](/quest/m0/README.md) - hardens the headless mixer and libraries before `m0` ships
