# [S] Offload Rust feature matrix, bench checks, and Rust-triggered browser smoke to Nightly

## Goal

Cut per-PR and local `just ci` CPU burn by moving low-signal compile-only matrix
and benchmark checks off every Rust source edit into path-scoped triggers and
[Nightly](/.github/workflows/nightly.yml), while closing the browser-smoke gap
for Rust-only API/preview changes:

- Every `rs/` edit still gates on `cargo check --locked -p moq-studio --no-default-features`
  (proving the shipped non-dev-dependency binary graph compiles without `nvidia`),
  while the remaining 5 variants of `just _check-features` run in the gate only
  on manifest/lockfile/pin edits (`Cargo.toml`, `Cargo.lock`, `rs/**/Cargo.toml`,
  `moq`) and nightly in `.github/workflows/nightly.yml`.
- `cargo check --locked --workspace --benches --features {{ features }},moq-studio/mixer-bench`
  is removed from `just test-rust` (saving ~22 crate checks on every `just ci`
  and `Queue / Check`) and moved to a dedicated `[tests.rust-benches]` task
  scoped to benchmark files and manifests plus Nightly.
- `.github/workflows/join.yml`'s `Browser smoke` job is extracted into a
  reusable `.github/workflows/browser-smoke.yml`, called by both `join.yml`
  (on `js/studio/**` pushes to `main`) and a new `smoke` suite in `nightly.yml`
  (scoped to `rs/moq-studio/src/api*`, `rs/moq-scene/`, `rs/moq-egress/`,
  `Cargo.lock`, `moq`, and `js/studio/`), so Rust-only API/preview regressions
  are caught nightly before release.

Non-goals: unifying `rust-test`, `rust-wire`, `render-sw`, and `rust-docs` onto
a single build setup (owned by
[unify-rust-gate-build](/quest/m0/unify-rust-gate-build.md)); slimming
`smokeShell`, `sh/smoke-web.sh`, or `js/studio/smoke.ts` (owned by
[slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md));
or weakening `render-sw` / `rust-test` / `rust-wire` blocking guarantees.

## Plan

Settled 2027-01-01 (`Orchestrator:` via `claude-opus-5-6` advice, narrowing the
Dec 31 full-matrix-on-every-`rs/`-edit gate decision for CPU-first efficiency):

- ✅ **Hybrid path-scoped + Nightly offload for feature matrix and benches**:
  keep `cargo check --locked -p moq-studio --no-default-features` blocking on
  every `rs/` change, scope the full 6-check matrix to manifest/lock/pin changes
  plus Nightly (`features` suite), and scope `--benches` (`mixer-bench`) to
  benchmark/manifest paths plus Nightly (rejected: keeping all 6 `cargo check`s
  + 22-crate `mixer-bench` check blocking every `rs/` edit; moving all feature
  checks entirely out of `gate` with zero non-dev-dep check on `rs/` edits).
- ✅ **Extract reusable `.github/workflows/browser-smoke.yml` for `join.yml`
  and Nightly**: add a `smoke` Nightly suite scoped to Rust/API/scene/JS paths
  so Rust-only changes get async Playwright verification without adding browser
  builds to `Queue / Check` (rejected: leaving Rust-only changes unsmoked until
  an unrelated JS edit triggers `join.yml`; running Playwright inside the merge
  queue).

Implementation steps:

1. **Split feature checks and move `--benches` out of `test-rust`
   (`justfile`, `quest.toml`)**:
   - In `justfile`:
     - Add `_check-no-default-features` running
       `cargo check --locked -p moq-studio --no-default-features` (and keep
       `_check-features` running the full 6-check matrix for manifest edits and
       Nightly, deduplicating so `_check-features` reuses or includes it).
     - Add `_check-benches` running
       `{{ clippy }} cargo check --locked --workspace --benches --features {{ features }},moq-studio/mixer-bench`.
     - Remove the `cargo check --locked --workspace --benches ...` line from
       `test-rust` (`justfile:112`).
   - In `quest.toml`:
     - Split `[tests.rust-feature-matrix]` into:
       - `[tests.rust-no-default-features]` (`tier = "gate"`, `paths = ["Cargo.lock", "Cargo.toml", "moq", "rs/", "rust-toolchain.toml"]`, `run = "just _check-no-default-features"`).
       - `[tests.rust-feature-matrix]` (`tier = "gate"`, narrowed to `paths = ["Cargo.lock", "Cargo.toml", "moq", "rs/**/Cargo.toml", "rust-toolchain.toml"]`, `run = "just _check-features"`).
     - Add `[tests.rust-benches]` (`tier = "gate"`, `paths = ["Cargo.lock", "Cargo.toml", "moq", "rs/**/Cargo.toml", "rs/**/benches/", "rs/moq-studio/src/benchmark.rs", "rs/moq-studio/src/lib.rs", "rs/moq-studio/src/summary.rs", "rust-toolchain.toml"]`, `run = "just _check-benches"`). Internal API refactors outside these paths (e.g., `engine/export.rs`, `ladder.rs`, `sharing.rs`, `moq-egress/src/`) are intentionally accepted as deferred to Nightly rather than re-triggering the 22-crate `mixer-bench` check on every Rust PR.
2. **Extract reusable `.github/workflows/browser-smoke.yml` and wire Nightly
   suites (`.github/workflows/browser-smoke.yml`, `.github/workflows/join.yml`,
   `.github/workflows/nightly.yml`)**:
   - Extract `join.yml`'s `smoke` job (`join.yml:83-112`) verbatim into
     `.github/workflows/browser-smoke.yml` (`workflow_call` with optional `mode`
     concurrency input, matching `software-render.yml`'s pattern), and call it
     from `join.yml` so Pages deploy gating is unchanged.
   - Extend `.github/workflows/nightly.yml`'s `suites` list from `["render"]` to
     `["render", "features", "smoke"]` (with corresponding `paths` entries and
     jobs):
     - `features`: runs `just _check-features` and `just _check-benches` in the
       default dev shell (or minimal Rust shell with `clippy`) on `ubuntu-24.04`
       when `Cargo.toml`, `Cargo.lock`, `rs/`, `moq`, `justfile`,
       `rust-toolchain.toml`, or workflow files change.
     - `smoke`: calls `./.github/workflows/browser-smoke.yml` when
       `rs/moq-studio/`, `rs/moq-scene/`, `rs/moq-egress/`, `js/studio/`,
       `Cargo.toml`, `Cargo.lock`, `bun.lock`, `package.json`, `moq`, or
       smoke/workflow files change.
   - Update `verdicts` `needs: [batch, render, features, smoke]` so every
     scheduled suite records its `quest-v1 schedule ...` checkpoint and
     `.github/workflows/alert.yml` reports any nightly failure.
3. **Update docs (`CONTRIBUTING.md`)**:
   - Update the `Nightly and alerts` section of `CONTRIBUTING.md` to document
     the `render`, `features`, and `smoke` nightly suites and note that full
     feature-matrix and bench checks run on manifest/bench edits and nightly.
4. **Verification**:
   - Run `just ci` (`actionlint`, `quest check`, affected Rust/JS tasks) and
     verify with `quest test --json --tier gate` on a simulated `rs/` source
     edit that `rust-no-default-features` is selected while `rust-feature-matrix`
     and `rust-benches` are skipped.

## Related

- [unify-rust-gate-build](/quest/m0/unify-rust-gate-build.md) - builds on this quest to unify the remaining Rust gate builds into one shared compile
- [revert-brittle-ci-guards-and-swole-flake](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md) - sibling `m0` CI/flake cleanup touching `quest.toml`
- [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md) - slims `smokeShell`, `browser-smoke.yml`, and `sh/smoke-web.sh` after extraction
- [cleanup-mixer-benchmark](/quest/m1/perf/cleanup-mixer-benchmark.md) - cleans up `benchmark.rs` and `summary.rs` (update `[tests.rust-benches]` paths when `summary.rs` is deleted)
