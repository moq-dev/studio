# [M] Gate GitHub Pages deploys on a real-browser Playwright smoke test

## Goal

Prevent broken web bundles from deploying straight to live GitHub Pages
(`join.studio.moq.dev`) by adding a fast headless Chromium smoke test against
`moq-studio --web-dir js/studio/dist` (`just smoke-web`) and gating
`.github/workflows/join.yml`'s `deploy` job on it.

Non-goals: building a heavy browser visual-diff framework, or pulling Chromium
into default Rust-only Nix dev shells.

## Plan

Decided 2026-12-29 and split into `m1` on 2026-12-30 with the maintainer
(`/quest-plan`):

- **Playwright deploy gate in `m1`:** ✅ keep real headless Chromium smoke
  gating for `.github/workflows/join.yml` as its own `m1` quest, separated from
  `m0`'s fast Rust↔TS and CLI/doc contract checks
  ([api-contract-and-doc-checks](/quest/m0/api-contract-and-doc-checks.md)) so
  `m0` does not block on Playwright/Chromium Nix shell wiring (rejected: keeping
  Playwright/Chromium bundled in `m0`; skipping browser smoke checks
  permanently).

Implementation steps:

1. **Pin Playwright and add a dedicated `devShells.smoke` (`flake.nix`, `package.json`, `bun.lock`)**:
   - Pin `playwright` in `package.json` matching `pkgs.playwright-driver.version`
     from `quest/nixpkgs` (following `moq/flake.nix:256,557` and
     `moq/test/smoke/AGENTS.md:5`), adding a dedicated `devShells.smoke` shell
     so default Rust-only shells do not pull Chromium.
2. **Add a deterministic headless Chromium smoke script (`js/studio/`, `justfile`)**:
   - Write a fast smoke script (`just smoke-web`) that boots a built
     `moq-studio --web-dir js/studio/dist` (using `--no-gpu`/noop test server
     mode or software Vulkan), opens `/` with `#token=...` and `/join/` with a
     minted invite fragment, and asserts:
     - zero uncaught page errors or console errors,
     - static assets (including `.wasm` under `X-Content-Type-Options: nosniff`)
       load with valid MIME types,
     - the producer page authenticates, connects `/api/v1/ws`, creates/edits a
       scene/item, and observes the round-tripped revision update,
     - `/join/` renders the guest join UI cleanly from a real minted invite.
3. **Gate GitHub Pages deploys in `.github/workflows/join.yml`**:
   - Add a `smoke` job to `.github/workflows/join.yml` so `deploy` depends on
     `needs: [build, smoke]` before publishing `js/studio/dist` to
     `github-pages`.

Validation: `just smoke-web`, `just ci --all`, `nix flake check --accept-flake-config`,
and `actionlint` pass cleanly.

## Required

- [boundary-and-web-serving-fixes](/quest/m0/boundary-and-web-serving-fixes.md) - fixes `.wasm` MIME serving under `nosniff` asserted by the browser smoke test

## Related

- [api-contract-and-doc-checks](/quest/m0/api-contract-and-doc-checks.md) - covers fast Rust-TS wire and CLI/doc contracts in `m0`
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - updates `/api/v1/preview` and `/api/v1/moq` exercised by the producer page
- [ci-noop-gpu-render-gate-and-kio-guards](/quest/m0/ci-noop-gpu-render-gate-and-kio-guards.md) - provides `Gpu::noop()` useful for fast smoke server startup
