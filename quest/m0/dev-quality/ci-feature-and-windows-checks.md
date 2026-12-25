# [S] Close feature-matrix, Windows CI, and ignored-test filter blind spots

## Goal

`just ci` compiles `vaapi`, standalone `moq-scene`, and `--no-default-features`,
verifies every `#[ignore]` test actually matches its named `just` recipe's
nextest `-E` filter, and
[`.github/workflows/windows-build.yml`](/.github/workflows/windows-build.yml)
runs `just check-rust` and `just test-rust` instead of only `cargo build`,
eliminating silent feature, Windows, and orphaned-test regressions.

Non-goals: moving Windows CI to a self-hosted runner (tracked in
[release-checks-fast](/quest/m0/release-checks-fast.md)) or wiring OIDC `mbx`
caching on Windows (tracked in
[Enable OIDC mbx and Flathub SDK caching on hosted Windows and Flatpak jobs](/quest/m0/ci-speed/hosted-windows-and-flatpak-mbx.md)).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Run `just check-rust && just test-rust` in `windows-build.yml` (rejected:
  `just check-rust` only, which skips Windows test hangs like `#370`; keeping
  `cargo build` until `mbx` lands, since `just test-rust` already runs clippy
  in the same build via `RUSTC_WORKSPACE_WRAPPER=clippy-driver`).

Why this matters:

- [`AGENTS.md`](/AGENTS.md) claims `just check` covers `vaapi`, yet
  [`justfile`](/justfile) omits `moq-studio/vaapi` from `features`, and
  `check-rust` checks neither standalone `moq-scene --features capture,pipewire,cef`
  nor `--no-default-features` (without `nvidia`). Dev-dep feature unification
  previously broke standalone builds (`#88`, `#355`).
- After `#294` fixed 36 Windows clippy dead-code errors and added
  `just check-rust` / `just test-rust` specifically for Windows,
  `windows-build.yml:33` still runs only `cargo build --locked -p moq-studio --features release`,
  never running clippy or tests on Windows (`#294`, `#370`).
- [`sh/check-ignore-recipes.sh`](/sh/check-ignore-recipes.sh) verifies only
  that `just <recipe>` exists in `justfile`, not that the test matches the
  hand-maintained nextest `-E` filter in `just render-sw` / `just shots` /
  `just v4l2loopback` — so a renamed module or new GPU test can silently stop
  running in nightly (`#165`).

Implementation steps:

1. **Close feature-matrix gaps in `justfile` and align `AGENTS.md` (`justfile`, `AGENTS.md`)**:
   - Add `moq-studio/vaapi` to `features` in `justfile`.
   - In `check-rust`, also check standalone `moq-scene` with its opt-in
     features (`cargo check --locked -p moq-scene --features capture,pipewire,cef`)
     and `--no-default-features` (`cargo check --locked -p moq-studio --no-default-features`)
     so dev-dependencies and default `nvidia` cannot hide missing cfg/feature
     gates.
   - Update `AGENTS.md` line 7 in the same commit to list `cef` alongside
     `capture`, `pipewire`, `vaapi`, `openh264` and state accurately that
     `just ci` covers them (matching `justfile`).
2. **Verify `#[ignore]` filter coverage (`sh/check-ignore-recipes.sh`)**:
   - Extend `sh/check-ignore-recipes.sh` (or add a lightweight companion check
     called by `just check`) to compare the ignored tests listed by
     `cargo nextest list --locked --workspace --features <features> --run-ignored only`
     against the union of the exact `-E` filters used in `just render-sw`,
     `just shots`, and `just v4l2loopback` (excluding only explicit
     `mod bench` benchmarks and subprocess-only helpers such as
     `a_studio_that_dies`). Fail `just check` if any ignored test is unmatched
     by its declared recipe filter.
   - Keep `check-ignore-recipes.sh` fast inside `just check` by avoiding extra
     compiles (or run the nextest-list parity check inside `just test-rust`
     after test binaries are already built).
3. **Upgrade `windows-build.yml` to run `just check-rust && just test-rust` (`.github/workflows/windows-build.yml`)**:
   - Install `just` and `cargo-nextest` (pinned `taiki-e/install-action`, as in
     other workflows) on `windows-latest` and run `just check-rust` followed by
     `just test-rust` (plus `cargo check --locked -p moq-studio --features release`
     if `release` adds any Windows feature not in `features`).
   - Confirm no `windows-latest` test regresses or hangs under `NEXTEST_PROFILE: ci`.

Validation: `just ci` passes locally, `actionlint` and `zizmor --offline .github`
pass, a deliberate unmatched `#[ignore]` test causes the ignore-filter check to
fail, and a branch dispatch of `windows-build.yml` passes `check-rust` and
`test-rust` on `windows-latest`.

## Related

- [Enable OIDC mbx and Flathub SDK caching on hosted Windows and Flatpak jobs](/quest/m0/ci-speed/hosted-windows-and-flatpak-mbx.md) - caches Windows compiles for the upgraded `windows-build.yml`
- [Truth-sync AGENTS.md/REVIEW.md, add Flatpak env-leak check, and log CEF GPU preflight](/quest/m0/dev-quality/agents-flatpak-env-and-cef-diag.md) - finishes the remaining `AGENTS.md`/`REVIEW.md` cleanup
