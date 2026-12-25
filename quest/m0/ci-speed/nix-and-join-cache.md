# [S] Fix Nix cache config, publish CEF/devShells to nix.kixel.quest, and speed up join.yml

## Goal

Eliminate 100% Nix binary cache misses on hosted runners, stop rebuilding 1.5
GiB `cef-156.0.15` on every `queue.yml` and hosted Nix job, and cut
[`.github/workflows/join.yml`](/.github/workflows/join.yml) from 6.1m median to
under 30s on warm caches.

Non-goals: changing `moq/js/libav`'s build upstream in `moq-dev/moq`, or
modifying NixOS runner host configuration in `kixel-ai/dotfiles`.

## Plan

Decided 2026-12-24 (maintainer, `/quest-plan`):

- ✅ GC-root `devShells.default` in `queue-build.yml` AND publish `cef` +
  `devShells` to `nix.kixel.quest` post-merge via OIDC `quest cache push`
  (rejected: GC-rooting `queue-build.yml` alone, which leaves hosted Nix jobs
  rebuilding `cef` for 90-126s).

Empirical findings:

- `.github/actions/nix/action.yml:7-9` omits `accept-flake-config = true`, so
  Nix on hosted runners prints `ignoring untrusted flake configuration setting
  'extra-substituters'` and never queries `https://nix.moq.dev`.
- `flake.nix:6-11` omits `https://nix.kixel.quest` (which serves `packages.quest`
  with HTTP 200 on Linux x64/arm64) and duplicates `rust-overlay` instead of
  `rust-overlay.follows = "quest/rust-overlay"`.
- `cef-156.0.15` (1.5 GiB) is 404 on both caches and is evicted from
  `/var/lib/ci-slot-public/store` between `queue.yml` runs, adding 90-115s to
  every `queue.yml` run (`51499523239`: 104.8s; `51276851569`: 114.9s).
- `join.yml` (`51099810244`, 375s on `ubuntu-24.04-arm`) spends 126.4s entering
  monolithic `devShells.default` (building `cef` just to get `bun`) and 223.4s
  compiling Emscripten `ffmpeg-9.0` inside `bun install` when the `moq` pin
  ages past `nix.moq.dev`'s 14-day TTL, for a 5.5s `vite build`.

Implementation steps:

1. **Fix `.github/actions/nix/action.yml`:**
   - Pass `extra-conf: |` with `accept-flake-config = true` and
     `max-jobs = auto` (or switch to pinned
     `cachix/install-nix-action@f0447bf06aa65bf41cbcb8dc59be1676534b620c # v32.1.1`
     with the same config).
2. **Update `flake.nix` (and `flake.lock`):**
   - Add `"https://nix.kixel.quest"` and
     `"nix.kixel.quest-2:VxG5pPqlpBKsAoH+pudaBvTehL5DRBbkMtblKZnK8qY="` to
     `nixConfig`.
   - Set `rust-overlay.follows = "quest/rust-overlay"` (and refresh `flake.lock`).
   - Add slim `devShells.join` (`bun` only) and `devShells.no-cef` (same as
     `default` without `CEF_PATH`), keeping `devShells.default` unchanged for
     normal dev/CI.
3. **Add `.github/workflows/nix-cache.yml` (modeled on `kixel-ai/quest/.github/workflows/nix-cache.yml`):**
   - Exact workflow path `.github/workflows/nix-cache.yml` (required by
     `nix.kixel.quest`'s OIDC publisher check).
   - Triggers: `push` to `main` on paths `flake.nix`, `flake.lock`,
     `.github/workflows/nix-cache.yml`, `.github/actions/nix/**`; weekly
     `schedule` (refreshes reused paths before `nix-public-ci`'s 30-day TTL);
     `workflow_dispatch`. `concurrency: { group: nix-cache-${{ github.ref }}, cancel-in-progress: false }`.
   - Matrix `[ubuntu-24.04, ubuntu-24.04-arm]`, `if: github.ref == 'refs/heads/main'`,
     job `permissions: { contents: read, id-token: write }`, workflow-level
     `contents: read`.
   - Build `devShells.default` (which closes over `cef-156.0.15`, `vaDrivers`,
     `alsaPlugins`, `rust-toolchain`) and `devShells.no-cef` with
     `nix develop --profile`, then publish their store paths with
     `quest cache push` (from `.#quest` or `nix run .#quest -- cache push`).
   - On non-push runs (`schedule` / `workflow_dispatch`), verify idempotency
     (second `quest cache push` uploads 0 paths) and empty-store substitution
     via `nix copy --from https://nix.kixel.quest --to "$RUNNER_TEMP/fresh"`.
4. **GC-root `devShells.default` in `.github/workflows/queue-build.yml:42`:**
   - Run
     `nix develop --profile "${XDG_CACHE_HOME:-$HOME/.cache}/nix-profiles/studio-devshell" --command just ci`
     so `ci-cache-gc.sh` retains the devShell and `cef` between runs on
     `azure-x64`.
5. **Speed up `.github/workflows/join.yml:30-46`:**
   - Add `filter: blob:none` to `actions/checkout`, install Bun directly via
     pinned `oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6 # v2.2.0`
     (matching the Bun version in `flake.lock`), and restore/save
     `actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0` for
     `moq/js/libav/dist` (`id: libav-cache`, keyed by runner arch + `moq`
     submodule commit SHA) and `~/.bun/install/cache` (keyed by runner arch +
     `hashFiles('bun.lock')`).
   - Note that `moq/js/libav/build.ts:13` unconditionally runs
     `rmSync(dist, { recursive: true, force: true })` during the root
     `package.json:26` `postinstall` script (the only lifecycle script across
     `package.json`, `js/join/package.json`, and `moq/js/*/package.json`), and
     without Nix on `PATH` it falls back to npm (which can lag `package.nix` or
     fail if unpublished). Therefore:
     - On a **cache hit** (`steps.libav-cache.outputs.cache-hit == 'true'`):
       skip `./.github/actions/nix` completely and run
       `bun install --frozen-lockfile --ignore-scripts`, preserving the
       restored `moq/js/libav/dist`, then `bun run --cwd js/join build`.
     - On a **cache miss** (`steps.libav-cache.outputs.cache-hit != 'true'`):
       run `./.github/actions/nix` conditionally (`if: steps.libav-cache.outputs.cache-hit != 'true'`)
       and run `bun install --frozen-lockfile` (without entering
       `devShells.default`, avoiding the 1.5 GiB `cef` build) so
       `moq/js/libav/build.ts` builds from the exact pinned `moq` source via
       `nix build ../..#moq-libav` and populates `moq/js/libav/dist` for
       subsequent runs, then `bun run --cwd js/join build`.

Validation: `nix flake check`, `nix develop .#join --command bun --version`,
`nix develop .#no-cef --command bash -c 'test -z "${CEF_PATH-}"'`,
`quest gate nix develop --command just ci`, `actionlint`,
`zizmor --offline .github`, and two consecutive branch dispatches of `join.yml`
confirming cold build succeeds via `nix build ../..#moq-libav` (no npm fallback,
no CEF build) and warm cache-hit build finishes in < 30s.

## Hosts

- linux - verifies Nix flake evaluation, devShells, and `just ci` on `nix`
- nix - needs Nix to evaluate and check `flake.nix` outputs
