# [M] Add path-scoped quest.toml tasks and skip redundant CI and libav rebuilds

## Goal

Changes that touch only docs, quests, or JavaScript skip Rust compilation and
testing in both local `just ci` and the merge queue, Rust-only changes skip
`bun install` and `moq/js/libav` Nix builds, and Rust changes no longer compile
the workspace 5 times sequentially or spend 9 seconds on `cargo fmt --check`.

Non-goals: weakening feature-matrix coverage from `#447` (standalone
`moq-scene`, `moq-studio --no-default-features`, and `moq-studio` without
dev-deps must still run when Rust or manifest inputs change), or changing
Nightly `software-render.yml` / `audit.yml` devShells (owned by
[slim-nix-shells-and-nightly-render](/quest/m0/ci-speed/slim-nix-shells-and-nightly-render.md)).

## Plan

Verified baseline measurements on `main` (`a8f97260`):

- **No `quest.toml` exists in `studio`** (unlike `moq/quest.toml`), and
  `.github/workflows/queue-build.yml:25-39` leaves `check-picks: false`. A
  1-file Markdown quest PR (`0e3d8d17`, `#590`, run `52364938721`) spent
  **147 s** on `mq-arm64-2` compiling 5 Cargo graphs and running 246 Rust
  tests; a docs-only PR (`a8f97260`, `#593`, run `52420847910`) still took
  **30 s** warm.
- **`justfile:43-55` + `70-75` runs 5 sequential Cargo builds across 4 feature
  / wrapper graphs** (`cargo clippy --workspace --all-targets` default
  features: ~18.5 s; `cargo check -p moq-studio --features ...`: ~25.5 s with
  only 2–4 `mbx` hits / 21–49 misses; `cargo check -p moq-studio
  --no-default-features`: ~10 s; `cargo check -p moq-scene`: ~20–25 s with 0
  `mbx` hits; then `RUSTC_WORKSPACE_WRAPPER=clippy-driver cargo nextest run
  --workspace --features ...`: ~32 s and 1,010 MiB stored locally). Those
  distinct check graphs also inflate `target/check/debug/deps` to **865 MB**
  per worktree (3× `libmoq_net`, 3× `libmoq_mux`, 4× `libsyn`).
- **`cargo fmt --all --check`** (`justfile:44`) took **9.0–9.3 s** in every
  measured Queue run (`52420847910`, `52302154226`, `52364938721`)—45% of a
  warm 20 s Queue run—because `cargo fmt --all` also formats local path
  dependencies (`Cargo.toml:26-43` points every `moq` crate into the `moq/`
  submodule) on every run.
- **`just check-other`** (`justfile:33`) runs `bun install --frozen-lockfile`
  unconditionally, which fires `package.json:24` `postinstall`
  (`moq/js/libav/build.ts:14-46`, spawning `python3` for an exclusive `flock`
  and invoking `nix build ../..#moq-libav`) even when `node_modules` and
  `moq/js/libav/dist` were already built for the current `bun.lock` and
  `HEAD:moq`—work `.github/workflows/join.yml:69-77` already skips with
  `--ignore-scripts` when its `HEAD:moq`-keyed cache hits.

Implementation steps:

1. **Add root `quest.toml` with path-scoped, content-addressed tasks**:
   - Model after `moq/quest.toml` (`[repo] invalidate_all`, `shell`,
     `task_cache = "public"`).
   - Define distinct tasks in `tier = "pr"` / `"gate"` so each runs only when
     its inputs change and caches passes by digest:
     - `tooling`: `sh/check-moq-pin.sh`, `sh/check-ignore-recipes.sh`,
       `quest check`, `actionlint`, `shellcheck`, `shfmt`, `taplo`, `nixfmt`.
     - `js`: `.bun-version` check, conditional `bun install`, `biome check`,
       `bun run check`, `bun run --cwd js/studio build`, `bun run test` —
       scoped to `js/`, `package.json`, `bun.lock`, `bunfig.toml`,
       `biome.jsonc`, `.bun-version`, `moq`.
     - `rust-deny`: `cargo deny --locked check licenses bans sources` — scoped
       to `Cargo.toml`, `Cargo.lock`, `deny.toml`, `rs/**/Cargo.toml`, `moq`.
     - `rust-docs`: `cargo nextest run --locked -p moq-scene --test docs`
       (`rs/moq-scene/tests/docs.rs:7-31` parses and validates TOML scene
       examples from `README.md` and `doc/**/*.md`) — scoped to `README.md`,
       `doc/`, and the Rust crate/manifest inputs so doc-only PRs still
       validate documented scene examples without building `moq-studio` or
       running the other 245 Rust tests.
     - `rust-test`: formatting check, full-feature clippy + `cargo nextest` +
       `sh/check-ignored-tests.sh` (plus bench compilation under the same
       feature set) — scoped to `rs/`, `README.md`, `doc/`, `Cargo.toml`,
       `Cargo.lock`, `rust-toolchain.toml`, `clippy.toml`,
       `.config/nextest.toml`, `rs/.rustfmt.toml`, `moq`,
       `sh/check-ignored-tests.sh` (or excluding `--test docs` from `rust-test`
       so `rust-docs` owns it without running it twice).
     - `rust-feature-matrix`: standalone `cargo check -p moq-studio --features
       ...`, `cargo check -p moq-studio --no-default-features`, and `cargo check
       -p moq-scene` — scoped to the Rust crate/manifest inputs so `#88`/`#355`
       /`#447` isolation coverage stays intact without rebuilding on non-Rust
       changes or redundant reruns.
   - Verify with `quest test --json` and `quest test --explain-key` that
     quest-only diffs select only `tooling`, doc-only diffs (`README.md` /
     `doc/`) select `tooling` + `rust-docs` (zero `moq-studio`/`js` builds),
     and JS-only or Rust-only diffs select only their affected tasks.
2. **Route local `just ci` through `quest.toml` and wire `.github/workflows/queue-build.yml` (uncached)**:
   - Update `just ci` (`justfile:81-97`) to run the tasks `quest test` selects
     against the merge base (using the local/public task cache for fast local
     iteration, with a full `--all` / `just ci --all` path when an explicit
     full run is wanted).
   - Per the settled `## Waiting` maintainer choice, wire
     `.github/workflows/queue-build.yml` to run the selected tasks **uncached**
     (`quest test --tier gate --no-cache` or invoking the selected task
     commands directly, matching `moq/quest.toml:4-5` so a cached pass can
     never mask a missed path input on the merge queue), preserving
     `sh/check-moq-main.sh` whenever `HEAD:moq` moves. Keep `just ci` working
     for callers on `main` while the workflow transitions (`queue.yml` pins
     `queue-build.yml@main`).
3. **Eliminate duplicate Rust clippy pass, the 9 s `cargo fmt` scan of `moq/`, and
   unconditional `libav` `postinstall` in `justfile`**:
   - Avoid running both a default-feature `cargo clippy --workspace
     --all-targets` in `check-rust` and a second full-feature `clippy-driver`
     build in `test-rust` during `just ci`: lint benches under the same
     `{{ features }}` graph as `test-rust` (or let `test-rust` perform the
     single workspace clippy pass) while keeping `just check-rust` complete for
     standalone callers.
   - Replace `cargo fmt --all --check` in `just check-rust` with an
     unconditional `rustfmt --edition 2024 --config-path rs/.rustfmt.toml
     --check` over tracked `rs/**/*.rs` files (e.g., via `git ls-files -z
     'rs/*.rs'`), so formatting checks only Studio's own Rust files instead of
     walking every path dependency in `moq/rs/`.
   - Record the `HEAD:moq` commit SHA in an untracked stamp file (e.g.,
     `node_modules/.studio-libav-moq-rev`) after a successful `bun install`
     that builds `moq/js/libav/dist`. In `just check-other`, pass `bun install
     --frozen-lockfile --ignore-scripts` only when `node_modules` matches
     `bun.lock`, `moq/js/libav/dist/libav-opus-aac-af.mjs` exists, and the
     stamp matches `git rev-parse HEAD:moq`—preventing stale `libav` reuse
     across submodule bumps while skipping `python3` + `nix build
     ../..#moq-libav` on warm runs.
4. **Update `CONTRIBUTING.md`** to document `quest test` and `quest gate` for
   local multi-agent validation alongside `just ci`.

Validation: `quest check`, `quest test --json` on synthetic quest-only,
doc-only, JS-only, and Rust-only diffs, and `just ci` itself on a quest-only
diff (confirming zero Rust/JS tasks run) and a doc-only diff (confirming only
`tooling` + `rust-docs` run); confirm warm Rust `just ci` drops the 9 s `fmt`
delay and `queue-build.yml` runs uncached.

## Waiting

- Maintainer: Should `.github/workflows/queue-build.yml` run only the `quest.toml` tasks selected by the candidate diff (uncached)?
  - Scope queue candidates by path, uncached (Recommended) - skips 30-147 s Rust builds on quest/doc/JS PRs while running every affected task fresh
  - Scope queue candidates by path and add a weekly full `just ci` on `main` - bounds any missed-path blind spot at low weekly CI cost
  - Keep full `just ci` in the merge queue and path-scope local `just ci` only - preserves exhaustive merge-queue checks with zero workflow change

## Related

- [bound-test-concurrency-and-wall-clock](/quest/m0/ci-speed/bound-test-concurrency-and-wall-clock.md) - cuts `test-rust` and `render-sw` thread fan-out and wall-clock time
- [slim-nix-shells-and-nightly-render](/quest/m0/ci-speed/slim-nix-shells-and-nightly-render.md) - slims CI devShells and fixes Nightly `software-render.yml` cache misses
