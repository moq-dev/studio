# [M] Unify the Rust gate build graph and eliminate parallel Cargo lock contention

## Goal

Stop every `just ci` and `Queue / Check` run touching `rs/` from compiling and
linking `moq-studio`, `moq-scene`, and `moq-egress` four separate times in
parallel across incompatible Cargo feature/wrapper signatures (~147 crate
compilations/checks, >2.0 GiB `mbx` uploads, ~44 Cargo lock waits, and 14.3 GiB
peak RAM per run):

- A single `[setup.rust-build]` step in `quest.toml` compiles the workspace test
  binaries **once** with `RUSTC_WORKSPACE_WRAPPER=clippy-driver`,
  `CLIPPY_ARGS=-Dwarnings`, `--workspace`, and `--features {{ features }}` via
  one shared `just` recipe.
- `rust-test`, `rust-wire`, `render-sw`, and `rust-docs` all declare
  `after = ["rust-build"]` and invoke `cargo nextest run` with that exact same
  `--workspace --features {{ features }}` + `{{ clippy }}` signature (so they
  reuse the already-built test binaries with zero extra `rustc` CPU, zero
  parallel `target/.cargo-lock` contention, and a single `mbx` upload pass).
- `just render-sw` fails closed on software encoding/decoding even when
  `nvidia`, `vaapi`, and `vulkan-video` are compiled in (clearing
  `CUDA_VISIBLE_DEVICES=""` and pointing `LIBVA_DRIVERS_PATH` at an empty
  directory, verifying Lavapipe fallback on x86_64 and aarch64, and setting
  `config.backend = moq_video::encode::Backend::Software` in
  `rs/moq-studio/src/api/test/room.rs::publish_video`).
- `[tests.tooling]` becomes zero-Cargo and no longer triggers on `.rs` source
  edits: `sh/check-dependencies.sh` moves to `[tests.rust-deny]`,
  `sh/check-ignore-recipes.sh` is deleted (with its recipe-existence check
  folded into `sh/check-ignored-tests.sh`), and `rs/` in `[tests.tooling]`
  `paths` is narrowed to `rs/**/*.md`.

Non-goals: offloading the 6-check feature matrix or `--benches` to Nightly
(owned by
[offload-rust-matrix-and-smoke-to-nightly](/quest/m0/offload-rust-matrix-and-smoke-to-nightly.md));
reworking `tests/docs.rs` scrapers or removing `timers.rs` (owned by
[revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md));
or rewriting `moq-egress` real-time socket tests.

## Plan

Settled 2027-01-01 (`Orchestrator:` via `claude-opus-5-6` advice):

- ✅ **Shared `[setup.rust-build]` + unified `--workspace --features {{ features }}`
  + `{{ clippy }}` signature across all four Rust nextest suites**: matching
  flags alone still lets four tasks hold `quest gate` reservations while queuing
  on Cargo's lock, whereas `[setup.rust-build]` compiles once up front and lets
  all four suites run immediately afterward without recompiling (rejected:
  matching flags without `[setup.rust-build]`; keeping separate `-p` / no-clippy
  builds per task).
- ✅ **Keep `README.md` ↔ `--help` in `rs/moq-studio/tests/docs.rs`**: Cargo
  builds a package's binaries for any integration test regardless of
  `CARGO_BIN_EXE_*` (and `tests/cli.rs` requires the binary anyway), and
  `README.md` is not in `rust-test`'s paths, so moving `--help` out of
  `tests/docs.rs` would neither avoid linking nor catch README-only edits. Keep
  only the parser spec ↔ `help_text()` check in `rs/moq-studio/src/test.rs`
  (rejected: moving README ↔ `--help` into `src/test.rs`).
- ✅ **Fail closed on software H.264 in `render-sw` and add `clippy` to
  `devShells.render`**: `moq-video`'s `Auto` probes NVENC, Vulkan Video, and
  VA-API before OpenH264, so unifying features without blocking hardware codecs
  could silently run hardware encoders on GPU workstations. Clearing
  `CUDA_VISIBLE_DEVICES=""` and `LIBVA_DRIVERS_PATH` to an empty directory plus
  setting `config.backend = moq_video::encode::Backend::Software` in
  `publish_video` (matching `rs/moq-scene/src/source.rs:2104`) forces software
  encoding cleanly at setup, and adding `clippy` to `devShells.render` keeps
  Nightly's `nix develop .#render --command just render-sw` working and sharing
  x86_64 `mbx` objects (rejected: maintaining a second unclipped `render-sw`
  build graph).
- ✅ **Make `[tests.tooling]` zero-Cargo and drop `.rs` source triggers**: move
  `sh/check-dependencies.sh` (5 `cargo tree` calls) into `[tests.rust-deny]`
  (manifest/lock/pin paths only), delete `sh/check-ignore-recipes.sh` by adding
  `just --show "$recipe"` to `sh/check-ignored-tests.sh`, and narrow `rs/` in
  `[tests.tooling]` `paths` to `rs/**/*.md` so `quest check` still validates
  linked crate READMEs without firing `tooling` on Rust code edits (rejected:
  dropping `rs/` completely from `tooling`, which would miss deleted
  `rs/moq-studio/README.md` links).

Implementation steps:

1. **Define one shared Rust test-build recipe and align all four nextest
   invocations (`justfile`, `quest.toml`)**:
   - In `justfile`:
     - Add `_build-rust-tests` running
       `{{ clippy }} cargo nextest run --no-run --locked --workspace --features {{ features }}`.
     - Align `test-rust`, `test-wire`, `_test-docs`, and `render-sw` to all run
       under `{{ clippy }}` with `--locked --workspace --features {{ features }}`
       (using `-E 'binary(=docs)'` for `_test-docs` instead of
       `-p moq-scene -p moq-studio --test docs` so the Cargo invocation and
       feature unification match `_build-rust-tests` identically).
     - Keep `just test-rust` usable standalone (Cargo makes `_build-rust-tests`
       a ~0.2s no-op when already built by `[setup.rust-build]`).
   - In `quest.toml`:
     - Add `[setup.rust-build]` with `inputs = [".config/nextest.toml", "Cargo.lock", "Cargo.toml", "clippy.toml", "moq", "rs/", "rust-toolchain.toml"]`
       and `run = "just _build-rust-tests"` (keep `inputs` strictly to Rust build
       inputs since setup `inputs` also select dependent tasks).
     - Set `after = ["rust-build"]` on `rust-test`, `render-sw`, `rust-docs`,
       and `rust-no-default-features` (so `rust-no-default-features` never runs
       concurrently against `rust-build` on `target/.cargo-lock`), and
       `after = ["js-install", "rust-build"]` on `rust-wire`. Do **not** add
       `after = ["rust-build"]` to `rust-feature-matrix` or `rust-benches`,
       because `[setup.rust-build]`'s `rs/` inputs would then re-select them on
       every Rust source edit.
2. **Fail closed on software codecs in `render-sw` and add `clippy` to
   `devShells.render` (`justfile`, `rs/moq-studio/src/api/test/room.rs`,
   `flake.nix`)**:
   - In `justfile`'s `render-sw` recipe:
     - Create an empty temp directory (cleaned up via `trap`) for
       `LIBVA_DRIVERS_PATH` and export `CUDA_VISIBLE_DEVICES=""` alongside
       `VK_DRIVER_FILES` (Lavapipe) and `LP_NUM_THREADS="${LP_NUM_THREADS:-2}"`
       so `moq-video`'s `Auto` selector cannot pick NVENC/NVDEC or VA-API on
       workstations with GPUs.
     - Verify `VK_DRIVER_FILES` keeps `vulkan-video` on Lavapipe/readback on
       both x86_64 and aarch64 Linux.
   - In `rs/moq-studio/src/api/test/room.rs::publish_video` (`room.rs:74-88`):
     - Set `config.backend = moq_video::encode::Backend::Software` on the
       `moq_video::encode::Config` (matching `rs/moq-scene/src/source.rs:2104`)
       so the test publisher selects software H.264 explicitly at setup rather
       than probing hardware encoders.
   - In `flake.nix:238-250`:
     - Add `"clippy"` to `devShells.render`'s Rust toolchain (e.g.
       `rust-minimal.override { extensions = [ "clippy" ]; }`) so Nightly's
       `nix develop .#render --command just render-sw` has `clippy-driver`
       available.
3. **Move `check-dependencies.sh`, delete `check-ignore-recipes.sh`, and narrow
   `tooling` (`justfile`, `quest.toml`, `sh/check-ignored-tests.sh`,
   `sh/check-ignore-recipes.sh`)**:
   - Move `sh/check-dependencies.sh` from `_check-tooling` into `_check-deny`
     (`justfile:44-57`), whose `[tests.rust-deny]` paths already cover
     `Cargo.lock`, `Cargo.toml`, `deny.toml`, `moq`, and `rs/**/Cargo.toml`.
   - Delete `sh/check-ignore-recipes.sh` and remove its call from
     `_check-tooling`.
   - In `sh/check-ignored-tests.sh:44-45`, verify each referenced recipe exists
     via `just --show "$recipe" >/dev/null` before evaluating
     `"${recipe//-/_}_filter"` so a typoed or deleted recipe still produces a
     clear error.
   - In `quest.toml` `[tests.tooling]`, replace `"rs/"` with `"rs/**/*.md"`
     (keeping `quest check` coverage for linked crate READMEs without triggering
     `tooling` on `.rs` source edits).
4. **Verification and before/after measurement**:
   - Run a cold `quest test --tier gate --all --no-cache` on Linux and record
     before/after measurements in the PR summary:
     - Number of `moq-studio` test builds (must be **1**).
     - Total Cargo `Compiling`/`Checking` invocations, `mbx` bytes
       uploaded/downloaded, `Blocking waiting for file lock` count, CPU time,
       and peak RAM.
   - Also time a docs-only diff (`README.md`) on **both** a warm checkout and a
     cold checkout (`--no-cache` / fresh `target/`), plus a JS-only diff
     (`js/studio/src/api.ts`) on a warm checkout, to measure the `[setup.rust-build]`
     cost when Rust is unchanged (and confirm whether keeping `rust-docs` after
     `rust-build` vs standalone is the right trade-off).
   - Verify `nix develop .#render --command just render-sw` succeeds on Linux.

## Required

- [offload-rust-matrix-and-smoke-to-nightly](/quest/m0/offload-rust-matrix-and-smoke-to-nightly.md) - settles `quest.toml` matrix/bench split first
- [revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md) - settles `tests/docs.rs`, `quest.toml` `[tests.rust-docs]`, and `flake.nix` first

## Related

- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - cuts `rust-test` execution CPU (`guests/test/model.rs`, `conditional_commands_are_atomic`)
