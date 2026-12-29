# [M] Enforce Rust-TS API and doc contracts and gate Pages deploys on a browser smoke test

## Goal

Eliminate silent drift between the Rust control API (`rs/moq-studio/src/api.rs`),
the TypeScript client/mocks (`js/studio/src/api.ts`,
`js/studio/src/producer/state.ts`, `js/studio/src/producer/fake.ts`),
and user documentation (`README.md`, `doc/`), and prevent broken web bundles
from deploying straight to live GitHub Pages (`join.studio.moq.dev`) by gating
`.github/workflows/join.yml` on a real headless Chromium smoke test against
`moq-studio --web-dir js/studio/dist`.

Non-goals: introducing an external OpenAPI codegen pipeline or heavy browser
visual-diff framework; keep contract tests fast, deterministic, and grounded in
the real Rust and TypeScript codebases.

## Plan

Decided 2026-12-29 with the maintainer (`VISION.md` / `AGENTS.md` audit
`/quest-plan`):

- **Contract & deploy gating:** ✅ enforce Rust ↔ TypeScript API and CLI/doc
  contracts mechanically and gate GitHub Pages deploys in `join.yml` on a
  real-browser smoke check (rejected: relying on hand-maintained `Fake` mocks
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
3. **Add a real-browser Playwright smoke test and gate `join.yml` deploy (`flake.nix`, `package.json`, `js/studio/`, `.github/workflows/join.yml`, `justfile`)**:
   - Pin `playwright` in `package.json` matching `pkgs.playwright-driver.version`
     from `quest/nixpkgs` (following `moq/flake.nix:256,557` and
     `moq/test/smoke/AGENTS.md:5`, adding a dedicated `devShells.smoke` or
     lightweight browser dev shell so default Rust-only shells do not pull
     Chromium).
   - Write a fast headless Chromium smoke script (e.g., `just smoke-web`) that
     boots a built `moq-studio --web-dir js/studio/dist` (or `--no-gpu`/noop
     test server mode or software Vulkan), opens `/` with `#token=...` and
     `/join/` with a minted invite fragment, and asserts:
     - zero uncaught page errors or console errors,
     - static assets (including `.wasm` under `X-Content-Type-Options: nosniff`)
       load with valid MIME types,
     - the producer page authenticates, connects `/api/v1/ws`, creates/edits a
       scene/item, and observes the round-tripped revision update,
     - `/join/` renders the guest join UI cleanly from a real minted invite.
   - Wire a `smoke` job into `.github/workflows/join.yml` so `deploy` depends
     on `needs: [build, smoke]` before publishing to `github-pages`.

Validation: `just ci --all`, `just smoke-web`, and `actionlint` pass; verify
introducing an undocumented CLI flag, broken Markdown link, or mismatched WS
command field fails the contract tests.

## Required

- [boundary-and-web-serving-fixes](/quest/m0/boundary-and-web-serving-fixes.md) - fixes `.wasm` MIME serving under `nosniff` asserted by the browser smoke test
- [docs-and-license-notice-accuracy](/quest/m0/docs-and-license-notice-accuracy.md) - clears existing `README.md` and `doc/` drift before the doc-contract gate enforces it

## Related

- [state-revision-and-ui-reactivity](/quest/m0/state-revision-and-ui-reactivity.md) - adds `ops_revision` and `"type": "ops"` WS messages covered by the Rust-TS contract test
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - updates `/api/v1/preview` and `/api/v1/moq` shapes covered by the contract and smoke tests
- [ci-noop-gpu-render-gate-and-kio-guards](/quest/m0/ci-noop-gpu-render-gate-and-kio-guards.md) - provides `Gpu::noop()` useful for fast contract tests
