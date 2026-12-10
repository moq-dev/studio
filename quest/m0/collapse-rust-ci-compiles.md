# [S] Collapse redundant Rust clippy, check, and nextest compiles in just ci

## Goal

`just ci` compiles the Rust workspace once on the hot local pre-push and merge-queue path instead of running four separate builds (`clippy` default features, `clippy --features`, `cargo check -p moq-studio --features`, and `cargo nextest run --features`), while preserving standalone `just check-rust` / `just test-rust` entrypoints and moving secondary feature-matrix lints to nightly/release checks.

Non-goals: removing PR CI triggers (owned by open PR [moq-dev/studio#275](https://github.com/moq-dev/studio/pull/275)) or crate-level compile-CPU refactors such as `panic=abort` and dev-erased containers (tracked in [moq-dev/studio#388](https://github.com/moq-dev/studio/issues/388)).

## Plan

Coordinate with open PR [moq-dev/studio#275](https://github.com/moq-dev/studio/pull/275), which also modifies `justfile` and workflows.

Today `just ci` (`just check` + `just test`) runs four separate Rust compiles across `check-rust` and `test-rust`:
1. `cargo clippy --locked --workspace --all-targets -- -D warnings` (default features)
2. `cargo clippy --locked --workspace --all-targets --features {{ features }} -- -D warnings`
3. `cargo check --locked -p moq-studio --features {{ features }}` (standalone binary check without test feature unification)
4. `cargo nextest run --locked --workspace --features {{ features }}`

Implementation guidance:

- Fuse `RUSTC_WORKSPACE_WRAPPER=clippy-driver` + `CARGO_BUILD_WARNINGS=deny` into `just test-rust` (or a combined Rust pass invoked by `just ci`) so the `--features {{ features }}` workspace build lints and compiles tests in a single pass instead of separate `clippy` and `nextest` passes. Verify any targets `cargo nextest` skips relative to `--all-targets` (benches, examples) remain covered.
- Move the secondary default-features `clippy` pass and standalone `-p moq-studio --features {{ features }}` feature-isolation `cargo check` into a dedicated `just check-features` recipe run by `.github/workflows/nightly.yml` and release checks rather than every local pre-push.
- Keep `just check-rust` and `just test-rust` working cleanly on Linux, macOS, and Windows (avoiding a double compile when `just ci` runs both).
- Measure warm and cold `just ci` wall time and CPU-seconds before and after on the same host and verify clippy warnings still fail `just ci`.

## Related

- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - cuts release-side check time
- [Nightly runs as a 6-hourly batch, scoped to what changed](/quest/m0/nightly-batch.md) - hosts the secondary feature-matrix checks
