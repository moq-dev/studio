# [S] Enforce Rust-TS API wire and documentation contracts

## Goal

Eliminate silent drift between the Rust control API (`rs/moq-studio/src/api.rs`),
the TypeScript client/mocks (`js/studio/src/api.ts`,
`js/studio/src/producer/state.ts`, `js/studio/src/producer/fake.ts`),
and user documentation (`README.md`, `doc/`) using fast, deterministic contract
tests in default `just ci`.

Non-goals: introducing an external OpenAPI codegen pipeline, or setting up
Playwright/Chromium browser smoke infrastructure (moved to
[browser-smoke-deploy-gate](/quest/m1/browser-smoke-deploy-gate.md)).

## Plan

Decided 2026-12-29 and refined 2026-12-30 with the maintainer (`/quest-plan`):

- **Fast contract checks in `m0`, browser smoke in `m1`:** ✅ keep cheap,
  deterministic Rust ↔ TypeScript API and CLI/doc contract checks in `m0` while
  splitting heavy Nix Playwright/Chromium `join.yml` deploy gating into `m1`
  so `m0` ships without waiting on Chromium Nix tooling (rejected: keeping
  Playwright/Chromium bundled in `m0`; relying on hand-maintained `Fake` mocks
  and prose reminders alone).

Implementation steps:

1. **Mechanically verify the Rust ↔ TypeScript wire contract (`rs/moq-studio`, `js/studio`)**:
   - Fix stale invalid paths in `js/studio/src/producer/fake.ts:41-42`
     (`"/clip.mp4"` / `"/logo.png"` -> `"clip.mp4"` / `"logo.png"`).
   - Add a deterministic contract test bridging `rs/moq-studio` and `js/studio`
     without hand-copied drift:
     - On the Rust side, verify every HTTP route body, query parameter, and WS
       `cmd` payload shape produced by `js/studio/src/api.ts` (and `fake.ts`'s
       fixture `State` / `Collection` JSON) parses cleanly against real
       `moq-studio` handlers / `moq_scene::Collection` / `WsCommand` serde
       types, and emit canonical JSON samples (`state`, `tick`, `ops` once
       landed, `ack`, `error`, `preview`, `invite`).
     - On the JS side, run `js/studio`'s `reduce()` and `Mixer` parser tests
       against those real Rust-emitted snapshots (or live `moq-studio` responses
       on `Gpu::noop`), guaranteeing field names, enum tags, and error shapes
       cannot diverge silently.
2. **Mechanically verify CLI flags, API routes, and Markdown links (`rs/moq-studio/tests/`, `rs/moq-scene/tests/docs.rs`, `quest.toml`)**:
   - Add a doc-contract test in `rs/moq-studio` verifying that:
     - every `--flag` printed by `moq-studio --help` appears in `README.md`
       (and every documented flag in `README.md`'s startup table still exists
       in `--help`),
     - every `/api/v1/...` HTTP route and WS command `op` in `api.rs` appears
       in `doc/api.md`,
     - every relative Markdown link and heading anchor across `README.md`,
       `VISION.md`, `AGENTS.md`, `CONTRIBUTING.md`, `REVIEW.md`, and `doc/`
       resolves to an existing file and heading.
   - Include the doc-contract test in `[tests.rust-docs]` in `quest.toml`
     (alongside `rs/moq-scene/tests/docs.rs`) and cover `VISION.md`,
     `AGENTS.md`, `CONTRIBUTING.md`, `REVIEW.md` in its path filter.

Validation: `just ci --all` passes; verify introducing an undocumented CLI flag,
broken Markdown link, or mismatched WS command field fails the contract tests.

## Required

- [docs-and-license-notice-accuracy](/quest/m0/docs-and-license-notice-accuracy.md) - clears existing `README.md` and `doc/` drift before the doc-contract gate enforces it

## Related

- [state-revision-and-ui-reactivity](/quest/m0/state-revision-and-ui-reactivity.md) - adds `ops_revision`, `"type": "ops"` WS messages, and tightened `#613` WS/error schemas covered by the Rust-TS contract test
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - updates `/api/v1/preview` and `/api/v1/moq` shapes covered by the contract test
- [ci-noop-gpu-render-gate-and-kio-guards](/quest/m0/ci-noop-gpu-render-gate-and-kio-guards.md) - provides `Gpu::noop()` useful for fast contract tests
- [browser-smoke-deploy-gate](/quest/m1/browser-smoke-deploy-gate.md) - adds real headless Chromium smoke coverage on top of these wire/doc contracts
