# [M] Speed up macOS CI with native Xcode checks, OIDC mbx, and release browser-test reuse

## Goal

Cut macOS CI wall time and runner-hours by 4x-6x on warm caches:
- [`.github/workflows/macos-check.yml`](/.github/workflows/macos-check.yml)
  drops Nix, Quest, and JS/Emscripten builds to run native `just check-rust`
  and `just test-rust` with Xcode's SDK and OIDC R2 `mbx-public` (sharing its
  `macOS-ARM64` cache with `macos.yml`).
- [`.github/workflows/macos.yml`](/.github/workflows/macos.yml) stays strictly
  `contents: read` for shipped signed releases (`release.yml` with
  `dry_run=false`, built from source without `mbx`); shared build/smoke steps
  move to a local composite action (`.github/actions/macos-bundle`) called by
  both `macos.yml` and a separate cached workflow
  (`.github/workflows/macos-cached.yml`) that enables OIDC R2 `mbx-public` for
  `nightly.yml`, standalone `release-checks.yml`, and `release.yml`
  `dry_run=true`.
- [`rs/moq-studio/tests/browser.rs`](/rs/moq-studio/tests/browser.rs) moves to
  `rs/moq-scene/tests/browser.rs` so `macos.yml`'s `Browser sources` step reuses
  the `--release` `moq-scene` + `cef-dll-sys` artifacts `bundle.sh` just built
  instead of compiling `moq-studio` + `eframe` + `egui` + `cef-dll-sys` cold in
  the `dev` profile (11m 33s in run `51602913141`).

Non-goals: moving macOS jobs off GitHub-hosted runners onto `mini` (covered by
[release-checks-fast](/quest/m0/release-checks-fast.md)), or using `mbx` for
shipped signed `.dmg` releases.

## Plan

Decided 2026-12-24 (maintainer, `/quest-plan`):

- ✅ Use OIDC R2 `mbx-public` on nightly, dry-run, and check workflows only;
  keep shipped `release.yml` artifacts (`sign: true`) built from source without
  `mbx`, matching `moq-dev/moq`'s supply-chain boundary (rejected: allowing
  `mbx-public` on shipped signed release builds).
- ✅ Fold [#411](https://github.com/moq-dev/studio/issues/411)'s macOS
  `setup-mbx` work into this quest (superseding
  [moq-dev/studio#412](https://github.com/moq-dev/studio/pull/412)'s
  `quest/m0/nightly-cache.md`) and resolve
  the Nix `apple-sdk` vs Xcode SDK cache split at the same time (rejected:
  leaving `#411` or `#412` separate).
- ✅ Keep shipped `macos.yml` strictly `contents: read` by moving shared
  bundle/test/smoke steps into `.github/actions/macos-bundle` and putting the
  OIDC-cached non-shipped job in `.github/workflows/macos-cached.yml`
  (rejected: keeping one `macos.yml` with `id-token: write`, because GitHub
  validates reusable-workflow `permissions` statically across all jobs in a
  called file and would force `release.yml`'s shipped `macos` call to grant
  `id-token: write`).
- ✅ Drop Nix, Quest, and JS/tooling lints from `macos-check.yml` and run
  native Xcode `just check-rust && just test-rust` with OIDC `mbx`, relying on
  Linux `queue.yml` for JS/shell/Nix/quest checks (rejected: retaining full
  `just ci` on macOS, which keeps the 8.6m Nix/Emscripten overhead and splits
  macOS `mbx` caches between Nix `apple-sdk` and Xcode SDK).

Implementation steps:

1. **Native Xcode `macos-check.yml` + OIDC `mbx`:**
   - Today `macos-check.yml` spends 8m 35s installing Nix, compiling `quest`,
     and running `bun install` (Emscripten `ffmpeg-9.0` build) + non-Rust lints
     already verified by `queue.yml` on Linux, and Nix's `apple-sdk` splits its
     `mbx` key from `macos.yml`'s Xcode SDK (`mbx/README.md`).
   - Add job-level `permissions: { contents: read, id-token: write }` on
     `macos-check.yml`'s `macos` job and on every caller job (`nightly.yml`'s
     `macos`, `release-checks.yml`'s `macos`, and `release.yml`'s
     `release-checks`; keep workflow-level `contents: read`; `macos-check.yml`
     is `workflow_call` only, never `pull_request`).
   - Set `fetch-depth: 0` and `filter: blob:none` on `actions/checkout` (needed
     by `setup-mbx` OIDC).
   - Remove `./.github/actions/nix` (or `kixel-ai/quest/.github/actions/setup-nix` if already migrated) and the Quest build step; install `ninja`
     via Homebrew (`HOMEBREW_NO_AUTO_UPDATE=1`), `just` and `cargo-nextest` via
     pinned `taiki-e/install-action@4fead11d320dd82fe0017341561c0da863a5896b # v2.91.7`,
     and `mbx` via pinned
     `kixel-ai/quest/.github/actions/setup-mbx@30239851d8b882026a69ec22d2e0c68ed79b5d22 # v0.39.22`
     with `auth: oidc`.
   - Run `just check-rust && just test-rust` (documented Nix-free in
     `justfile:33-53`).
2. **Isolate OIDC `mbx` in `macos-cached.yml` via `.github/actions/macos-bundle`:**
   - Extract the shared `macos.yml` `bundle` steps (Ninja install, `bundle.sh`,
     ad-hoc `sign.sh`, `Browser sources`, Python setup, `dmg.sh`, FFmpeg,
     `smoke.sh`) into a local composite action `.github/actions/macos-bundle` so
     build logic is never duplicated.
   - Keep `.github/workflows/macos.yml` strictly `contents: read` (no
     `id-token: write`, no `setup-mbx`, keeping its `jobs.bundle.strategy.matrix`
     for `release.yml`'s asset verifier) for shipped signed releases and
     uncached `workflow_dispatch`.
   - Add `.github/workflows/macos-cached.yml` (`workflow_call` +
     `workflow_dispatch`, job `permissions: { contents: read, id-token: write }`,
     checkout `fetch-depth: 0` + `filter: blob:none`, pinned `setup-mbx` with
     `auth: oidc`, then `./.github/actions/macos-bundle` and artifact upload).
   - Point `nightly.yml`'s `macos-app` and `release-checks.yml`'s `macos-app`
     at `./.github/workflows/macos-cached.yml` (with job-level
     `permissions: { contents: read, id-token: write }`). In `release.yml`,
     gate `jobs.macos` (`./.github/workflows/macos.yml`, strictly
     `contents: read`) on `if: ${{ !inputs.dry_run }}` and add
     `jobs.macos-dry-run` (`if: ${{ inputs.dry_run }}`, calling
     `./.github/workflows/macos-cached.yml` with `mode: ship-dry-run` and
     `permissions: { contents: read, id-token: write }`), wiring `publish` to
     `needs: [preflight, release-checks, macos]` and `dry-run` to
     `needs: [preflight, release-checks, macos-dry-run]`.
3. **Move `tests/browser.rs` to `rs/moq-scene/tests/browser.rs`:**
   - `rs/moq-studio/tests/browser.rs` imports zero symbols from `moq_studio` —
     only `moq_scene`, `moq_video`, `moq_audio`, `moq_net`, `kio`, `wgpu`,
     `tempfile`, and `tokio`.
   - Move it to `rs/moq-scene/tests/browser.rs`. On macOS keep reading
     `MOQ_STUDIO_APP`; on Linux replace `env!("CARGO_BIN_EXE_moq-studio")` with
     `std::env::var_os("MOQ_STUDIO_BIN")` (panicking with a clear message
     naming `just render-sw` when unset).
   - Add `net`, `io-util`, and `rt-multi-thread` to `tokio` under
     `rs/moq-scene/Cargo.toml`'s `[dev-dependencies]` (confirm whether gating
     `tokio/test-util` improves `--release` dependency reuse; `cef-dll-sys`,
     `wgpu`, `naga`, `blitz`, `stylo`, `tract`, `openh264`, and `sonora` do not
     depend on `tokio` and reuse `bundle.sh`'s `--release` build directly).
   - Update `.github/actions/macos-bundle`'s `Browser sources` step to run:
     `cargo test --locked --release -p moq-scene --features capture,cef --test browser -- --include-ignored --test-threads=1`
   - Update `justfile:78` (`render-sw`) to build only the helper binary
     (`cargo build --locked -p moq-studio --bin moq-studio --features cef`) and
     run `MOQ_STUDIO_BIN="$PWD/target/debug/moq-studio" cargo nextest run --locked -p moq-scene --features cef --run-ignored only -E 'binary(browser)'`
     (absolute path because `cargo-nextest` runs tests with package root
     `rs/moq-scene` as cwd).

Validation: local `quest gate nix develop --command just ci` and
`just render-sw` (Linux), `just check-rust && just test-rust` on macOS,
`actionlint`, `zizmor --offline .github`, and live branch dispatches of
`macos-cached.yml` and `release.yml` (`dry_run=true`) confirming static
permission validation passes, `Browser sources` compiles in ~1-2m instead of
11.5m, and `setup-mbx` reports remote hits on a second run.

## Hosts

- macos - verifies native Xcode `check-rust`/`test-rust` and `--release` app-bundle browser tests

## Related

- [#411](https://github.com/moq-dev/studio/issues/411) - closed by the epic README once both macOS `mbx` and `software-render.yml` parallelization land
- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - tracks future `public-macos` self-hosted runner on `mini`
