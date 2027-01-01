# [S] Slim Playwright smoke Nix shell, Pages workflow, and browser smoke harness

## Goal

Keep the real-browser Playwright + private `/api/v1/moq` Pages deploy gate
(`#633`, `#667`), while cutting its Nix closure bloat, duplicate CI builds, and
harness fragility:

- `flake.nix`'s `smokeShell` no longer inherits the entire `studioShell`
  (`rust-analyzer`, `clippy`, `biome`, `shellcheck`, `vaDrivers`, etc.), stops
  duplicating `PLAYWRIGHT_*` exports across `shellHook` and `env`, and installs
  only the browser needed (Chromium) if nixpkgs supports it.
- `.github/workflows/join.yml`'s `smoke` job reuses the `build` job's
  `js/studio/dist` artifact instead of rebuilding `js/studio` a second time.
- `sh/smoke-web.sh` eliminates its duplicate Playwright version check and
  untracked background `cat`, and supports reusing a pre-built `js/studio/dist`
  bundle.
- `js/studio/smoke.ts` uses Playwright's native `page.on("websocket")` frame
  events instead of monkey-patching `window.WebSocket`, and isolates `preview()`
  and `producer()` state cleanly.

Non-goals: weakening the real-browser `/api/v1/moq` H.264 pixel verification
from `#667`, or removing the Pages deploy smoke gate.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- ✅ **Slim `smokeShell` / `join.yml` / `sh/smoke-web.sh` / `js/studio/smoke.ts`
  while keeping the real-browser Playwright + MoQ preview smoke gate**
  (rejected: leaving `smokeShell` inheriting `studioShell` and rebuilding `dist`
  twice in `join.yml`).

Implementation steps:

1. **Slim `smokeShell` in `flake.nix:203-222`**:
   - Replace `inputsFrom = [ studioShell ]` with only the minimal packages
     `sh/smoke-web.sh` actually needs (`rust-minimal`, `bun`, `python3` — needed
     by `moq/js/libav/stage.ts` during `bun install` — `just`, `jq`, `cmake`,
     `nasm`, `pkg-config`, `vulkan-loader`, `lavapipeIcd`, and Playwright
     Chromium — using `pkgs.playwright-driver.browsers.override {
     withFirefox = false; withWebkit = false; withFfmpeg = false; }` if
     supported by the pinned nixpkgs, otherwise documenting why the full
     `browsers` derivation is required).
   - Remove the copy-pasted `export PLAYWRIGHT_*` lines from `shellHook`
     (`flake.nix:207-211`) since `env` (`flake.nix:216-218`) already exports
     them.
   - Verify `.github/workflows/nix-cache.yml` still caches `devShells.*.smoke`
     cleanly with a smaller closure.
2. **Stop double-building `js/studio/dist` and cut redundant `smoke` setup in
   `.github/workflows/browser-smoke.yml` and `.github/workflows/join.yml`**:
   - Pass the built `js/studio/dist` artifact from `join.yml`'s `build` job into
     `browser-smoke.yml` (and allow `sh/smoke-web.sh` to skip `bun run build`
     when given a pre-built bundle via an env var/flag while keeping
     `just smoke-web` building locally by default).
   - Drop `fetch-depth: 0` on `browser-smoke.yml`'s checkout (use the default
     shallow checkout; nothing in `sh/smoke-web.sh` needs git history).
   - Cache `~/.bun/install/cache` in `browser-smoke.yml` and use
     `bun install --frozen-lockfile --ignore-scripts` when reusing pre-built
     `dist` so `smoke` stops re-downloading npm packages or re-staging `libav`.
   - Measure `CARGO_PROFILE_DEV_DEBUG=false` (matching `software-render.yml`) in
     `browser-smoke.yml` and keep it only if measured `mbx` transfer bytes drop.
   - Do **not** add an `actions/cache` entry for `target/debug/moq-studio`: a
     sound key includes `rs/`, `moq`, and `Cargo.lock`, which churn more often
     than `js/studio/`, so it would mostly miss while competing for the repo's
     10 GiB Actions cache budget (and rely on `mbx` instead).
   - Tighten the 45-minute job timeout once measured with the slimmer shell and
     reused bundle.
3. **Clean up `sh/smoke-web.sh`**:
   - Keep pre-allocating the port up front (since `--join-page
     http://127.0.0.1:$studio_port/join/` must be known at launch unless
     `moq-studio` learns a self-origin default), or support self-origin
     `--join-page` if switching to `--listen 127.0.0.1:0`.
   - Remove the duplicate Playwright version check (`sh/smoke-web.sh:7-12` vs
     `js/studio/smoke.ts:334-341`), keeping one authoritative check.
   - Track the background `cat <&"$server_output" >&2 &` PID (`sh/smoke-web.sh:88`)
     in `cleanup()` so no background process is leaked on exit.
4. **Clean up `js/studio/smoke.ts`**:
   - Replace the `window.WebSocket` Proxy monkey-patch (`smoke.ts:270-282`)
     with Playwright's built-in `page.on("websocket", ws => ws.on("framereceived", ...))`
     (matching `preview()` at line 211).
   - Reset or isolate state between `preview()` and `producer()` (`smoke.ts:352-357`)
     so `producer()` does not depend on mutations left behind by `preview()`.
5. **Verification**: Run `just ci` (`_check-tooling`, `nixfmt`, `shellcheck`,
   `shfmt`, `actionlint`, `_check-js`) and `nix develop .#smoke -c just smoke-web`
   on Linux.

## Required

- [offload-rust-matrix-and-smoke-to-nightly](/quest/m0/offload-rust-matrix-and-smoke-to-nightly.md) - extracts reusable `.github/workflows/browser-smoke.yml` from `join.yml` first

## Related

- [revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md) - also edits `flake.nix` to revert `#659`'s `swole` input
- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - sibling `m1` verification cleanup
