# [S] Slim Nix devShells, deduplicate Biome, and fix Nightly software-render cache bloat

## Goal

Lightweight CI jobs (`Audit`, `Software render`) fetch only the Nix tools they
actually need, Nightly `software-render.yml` reuses `mbx` cache without
`debuginfo` inflation or 94 C/C++ bypasses (cutting its 4m 40s compile and
3.6 GiB S3 upload), and per-worktree `node_modules` drops its 89 MB
`@biomejs/cli-*` binary when nixpkgs provides a compatible Biome 2.6+ package.

Non-goals: changing `devShells.default`'s local developer UX (`rust-analyzer`
and `rust-src` remain in `devShells.default`), or rewriting `queue-build.yml`
path scoping (owned by
[path-scoped-quest-ci](/quest/m0/ci-speed/path-scoped-quest-ci.md)).

## Plan

Verified current evidence on `main` (`a8f97260`):

- **Monolithic `devShells.default` in `Audit`**:
  `.github/workflows/audit.yml:15-24` checks out without `filter: blob:none`
  and runs `nix develop --command just audit`, downloading `mesa-26.3.1`,
  `rustc`, `rust-src`, `rust-analyzer`, `clippy`, `rustfmt`, `gcc`, `bun`,
  `cmake`, `nasm`, and all linters for **34 s** (`17:12:36` → `17:13:10` in
  run `52344811817`) just to run a **6 s** `cargo deny --locked check
  advisories`.
- **Nightly `software-render.yml` 4m 40s compile & 3.6 GiB upload**:
  `.github/workflows/software-render.yml:19-44` runs on GitHub-hosted
  `ubuntu-24.04` (x86_64) without `CARGO_PROFILE_DEV_DEBUG=false`, so
  `Cargo.toml:67-70` (`debug = "line-tables-only"`) builds `[unoptimized +
  debuginfo]` artifacts, and it pulls the full `devShells.default`. In run
  `52344616795`, `mbx` reported `11 hits, 0 misses, 569 not looked up, 106
  bypassed (94 cc-unknown-flag, 6 build-script-declarations-pending, 6
  cc-missing-output); 666.1 MiB downloaded, 3.6 GiB uploaded, 4.3 GiB stored
  locally` and took **4m 40s** to compile.
- **89 MB per-worktree Biome duplication**: in `node_modules` (**197 MB**
  total), `@biomejs/cli-darwin-arm64` alone is **89 MB** (46%), installed via
  `package.json:30` (`@biomejs/biome: ^2.6.4`) into every worktree that runs
  `bun install`.

Implementation steps:

1. **Add lean CI devShells in `flake.nix` and wire `audit.yml` + `software-render.yml`**:
   - Add `devShells.audit = pkgs.mkShellNoCC { packages = [ pkgs.rust-bin.stable."1.98.1".minimal pkgs.cargo-deny pkgs.just ]; };`
     (minimal pinned `cargo`/`rustc` with zero extra extensions so `cargo deny`
     and `cargo metadata` run without host rustup or `mesa`/`bun`/`gcc`,
     matching `devShells.join`) and update `.github/workflows/audit.yml` to
     check out with `filter: blob:none` and run `nix develop .#audit --command
     just audit`.
   - Add `devShells.render` (Linux software-render shell: minimal pinned
     `rust-bin.stable."1.98.1".minimal` without `rust-analyzer`, `rust-src`,
     `rustfmt`, or `clippy`, plus `cargo-nextest`, `just`, `cmake`, `nasm`,
     `pkg-config`, `vulkan-loader`, and `lavapipeIcd`, omitting `bun`,
     `actionlint`, `shellcheck`, `shfmt`, `taplo`, `nixfmt`, and `cargo-deny`).
     **Share `studioShell`'s Linux `env` (`LD_LIBRARY_PATH`, `MESA_LVP_ICD`,
     `NIX_NO_SELF_RPATH`) and its `mbx` Cargo/CC/CXX `shellHook`** so `cargo`
     and `cc`/`c++` continue routing through `mbx` and Vulkan loads Lavapipe.
     Update `.github/workflows/software-render.yml` to run `nix develop
     .#render --command just render-sw`.
   - Update `.github/workflows/nix-cache.yml` to push the new CI shell
     closures alongside `default` so hosted runners substitute from
     `https://nix.kixel.quest`.
2. **Fix Nightly `software-render.yml` debuginfo & `mbx` cache hit rate**:
   - Set `CARGO_PROFILE_DEV_DEBUG: "false"` in
     `.github/workflows/software-render.yml` (matching dotfiles and Queue
     runners) so artifacts and `s3://mbx-public` uploads shrink ~40%.
   - Diagnose why consecutive x86_64 Nightly runs report `569 not looked up`
     and `94 cc-unknown-flag` (`openh264-sys2` / C/C++ wrapper flags, remote
     cache lookup/prediction behavior across ephemeral runners) and fix the
     studio-side configuration or file an upstream `mbx` issue if a compiler
     flag needs `mbx` support. Keep `render-sw` on `--features
     moq-studio/openh264` (Queue runs arm64, so adding `vaapi`/`vulkan-video`
     to x86_64 Nightly would only compile and upload more code).
3. **Move Biome into `flake.nix` if nixpkgs carries Biome >= 2.6**:
   - Check the `pkgs.biome` version in the pinned `quest/nixpkgs`. If it is
     `>= 2.6.0` and accepts `biome.jsonc` cleanly, add `pkgs.biome` to
     `devShells.default`, remove `@biomejs/biome` from `package.json`, refresh
     `bun.lock`, update `justfile` (`bun biome` → `biome`) and `package.json`
     `"fix"` script, and drop the `./node_modules/...` `$schema` path in
     `biome.jsonc`. If nixpkgs is still on Biome 1.x or incompatible, document
     the version blocker in the PR and leave Biome in `package.json` (where
     `quest.toml` path scoping already avoids installing it in non-JS
     worktrees).

Validation: `just ci` passes; `nix develop .#audit --command just audit` and
`nix develop .#render --command just render-sw` succeed on Linux; dispatch
`nightly.yml` (`measure=render`) and `audit.yml` to confirm faster Nix closure
fetches, smaller `mbx` upload size, and improved cache hits.

## Related

- [path-scoped-quest-ci](/quest/m0/ci-speed/path-scoped-quest-ci.md) - avoids installing `node_modules` at all on non-JS worktrees
- [bound-test-concurrency-and-wall-clock](/quest/m0/ci-speed/bound-test-concurrency-and-wall-clock.md) - cuts the 32 s `room.rs` test tail inside `render-sw`
