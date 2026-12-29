# [S] Fix Nix render shell, Nightly mbx cache split, quest.toml scoping, and JS install stamps

## Goal

Restore NixOS compatibility, unified `mbx` toolchain caching, `docs.rs` Clippy
coverage, and accurate submodule/JS dependency invalidation across `flake.nix`,
`quest.toml`, `justfile`, `.github/workflows/`, and `sh/install-js.sh` after
`#599` and `#609`.

Non-goals: reversing `#599`'s `CARGO_PROFILE_DEV_DEBUG: "false"` Nightly
artifact-size optimization, re-adding `#609`'s duplicate default-feature Clippy
pass to the gate, investigating upstream `mbx` C-adapter flags
(`jdx/mr-boxington#1432`) or residual `not looked up` counts tracked in
[#601](https://github.com/moq-dev/studio/issues/601), or changing the merge
queue's path-scoped uncached policy settled in `#607`.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

1. **Fix `devShells.render` and unused shell/workflow triggers (`flake.nix`, `.github/workflows/join.yml`)**:
   - Switch `devShells.render` (`flake.nix:211`) from `pkgs.mkShellNoCC` to
     `pkgs.mkShell` so `openh264` C/C++ compilation and Rust linking use the
     pinned `quest/nixpkgs` toolchain (fixing NixOS and keeping `mbx` compiler
     keys aligned with `quest/nixpkgs` instead of falling back to host
     `/usr/bin/gcc`).
   - Split `linuxShellEnv` so `devShells.render` puts only `pkgs.vulkan-loader`
     (not `pkgs.libva`) in `LD_LIBRARY_PATH`.
   - Keep `CARGO_PROFILE_DEV_DEBUG: "false"` in
     `.github/workflows/software-render.yml:27` as settled in `#599` (its
     measured 3.6 GiB upload reduction has no offsetting x86_64 `default` CI
     cache producer).
   - Delete broken/unused `devShells.join` (`flake.nix:196-201`, which omits
     `just` and is unused by `join.yml` and `nix-cache.yml`) and drop the dead
     `flake.lock` path trigger and stale comment from
     `.github/workflows/join.yml:20,69` so flake bumps do not trigger needless
     Pages deploys.
2. **Fix `quest.toml` path filters, `docs.rs` Clippy gap, and `justfile` drift (`quest.toml`, `justfile`)**:
   - Verify and fix submodule path matching: replace or pair `"moq/"` with
     `"moq"` across `quest.toml` tasks so a gitlink-only bump (e.g., `8eb74f5d`,
     which reports path `moq` with no trailing slash) never skips CI locally or
     in `queue-build.yml`. Verify with `quest test --tier gate --json` against a
     gitlink-only diff.
   - Keep `#609`'s single full-feature Clippy pass in `[tests.rust-test]` (do
     not re-add the 18.5 s duplicate default-feature Clippy pass; standalone
     feature compilation stays covered by `[tests.rust-feature-matrix]`).
   - Lint `rs/moq-scene/tests/docs.rs` with Clippy by running `[tests.rust-docs]`
     under `RUSTC_WORKSPACE_WRAPPER=clippy-driver CLIPPY_ARGS=-Dwarnings`,
     narrow `[tests.rust-docs]` paths from `"rs/"` to `"rs/moq-scene/"`, and
     include `.config/nextest.toml`.
   - Remove non-existent `shell = ["nix/"]` (`quest.toml:3`), add `.gitignore`
     to `[tests.js]`, and add `.gitmodules` to `[tests.tooling]`.
   - Deduplicate `justfile` and `quest.toml` so `just check` / `just test` and
     `quest.toml` cannot drift again.
3. **Fix `sh/install-js.sh` staleness and races (`sh/install-js.sh`, `justfile`)**:
   - Read the checked-out submodule revision (`git -C moq rev-parse HEAD`)
     instead of the committed gitlink (`git rev-parse HEAD:moq`) so
     `just upgrade-moq` never builds against a stale `moq/js/libav/dist` before
     committing.
   - Include `package.json` and `bunfig.toml` hashes in the stamp (not just
     `bun.lock`), verify the full `moq/js/libav/dist/` output set (including
     `.wasm` / `package.json`, or delegate directly to `moq/js/libav/stage.ts`
     instead of skipping scripts blindly), write stamps atomically via temp
     file + `mv`, and route `just join` (`justfile:112`) through
     `sh/install-js.sh`.

Validation: `nix flake check --accept-flake-config`, `nix develop .#render --command just render-sw` (verifying `which cc` resolves into `/nix/store`), `quest test --tier gate --json` on synthetic `moq`-only / docs / JS / Rust diffs, `just ci --all`, and `quest check`.

## Related

- [#601](https://github.com/moq-dev/studio/issues/601) - Nightly `mbx` no-prediction counts may improve once `mkShellNoCC` uses the pinned `quest/nixpkgs` toolchain instead of host `/usr/bin/gcc`
