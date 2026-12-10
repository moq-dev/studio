# [S] Collapse redundant Rust clippy and nextest compiles in just ci

## Goal

`just ci` (and Windows `.githooks/pre-push`) stops compiling the full `--features {{ features }}` workspace twice by fusing `clippy-driver` into `just test-rust`, while keeping the two lightweight compile guards in `just ci`: default-features compilation (`cargo check --locked --workspace --all-targets`) and standalone binary feature isolation (`cargo check --locked -p moq-studio --features {{ features }}`).

Non-goals: removing PR CI triggers (owned by open PR [moq-dev/studio#275](https://github.com/moq-dev/studio/pull/275)), dropping default-features or standalone `moq-studio` feature-isolation compile coverage from `just ci`, or crate-level compile-CPU refactors such as `panic=abort` and dev-erased containers (tracked in [moq-dev/studio#388](https://github.com/moq-dev/studio/issues/388)).

## Plan

Coordinate with open PR [moq-dev/studio#275](https://github.com/moq-dev/studio/pull/275), which also modifies `justfile` and workflows.

Today `just ci` (`just check` -> `just check-rust`, then `just test` -> `just test-rust`, and on Windows `.githooks/pre-push` calls `just check-rust` + `just test-rust`) runs four separate Rust compiles:
1. `cargo clippy --locked --workspace --all-targets -- -D warnings` (default features)
2. `cargo clippy --locked --workspace --all-targets --features {{ features }} -- -D warnings`
3. `cargo check --locked -p moq-studio --features {{ features }}` (standalone binary check preventing test dev-dependency feature leakage, as caught in `#88`)
4. `cargo nextest run --locked --workspace --features {{ features }}`

Implementation guidance:

- Fuse the full-feature `clippy` lint directly into `just test-rust` via `RUSTC_WORKSPACE_WRAPPER=clippy-driver` + `CARGO_BUILD_WARNINGS=deny` (confirming the pinned Cargo toolchain supports `CARGO_BUILD_WARNINGS=deny`, or falling back to workspace-scoped `-D warnings` if not, and verifying any targets `cargo nextest` skips relative to `--all-targets` such as benches/examples stay covered).
- Simplify `just check-rust` so it no longer repeats the full-feature `cargo clippy` compile when `just ci` or Windows `.githooks/pre-push` runs `just check-rust` followed by `just test-rust`:
  - Keep `cargo fmt --all --check`.
  - Keep `cargo check --locked --workspace --all-targets` (default features, metadata-only compile guard so `#[cfg(feature = "...")]` misses never break default `cargo build` / `cargo run -p moq-studio` on `main`).
  - Keep `cargo check --locked -p moq-studio --features {{ features }}` (metadata-only standalone feature-isolation guard so dev-dependency features never hide a missing dependency feature in `moq-studio`).
- Keep `just check-rust` and `just test-rust` working cleanly on Linux, macOS, and Windows so every caller (`just ci`, Windows `.githooks/pre-push`, and standalone runs) gets the single fused full-feature build automatically.
- Measure before and after wall time and CPU-seconds of `just ci` (warm and cold, plus the cost of switching between `just ci` and `just render-sw` / `cargo run` so `RUSTC_WORKSPACE_WRAPPER` does not reintroduce workspace rebuild churn locally), and verify clippy warnings still fail `just ci`.

## Related

- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - cuts release-side check time
- [Nightly runs as a 6-hourly batch, scoped to what changed](/quest/m0/nightly-batch.md) - coordinates scheduled CI suites
