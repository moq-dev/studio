# [S] Extract rs/moq-studio-v4l2 crate and run v4l2loopback.yml without Nix or CEF

## Goal

Cut [`.github/workflows/v4l2loopback.yml`](/.github/workflows/v4l2loopback.yml)
from 9.3m median to ~1-1.5m (even cold) by extracting
[`rs/moq-studio/src/vcam/v4l2.rs`](/rs/moq-studio/src/vcam/v4l2.rs) into a
minimal workspace crate `rs/moq-studio-v4l2` and running `v4l2loopback.yml`
natively on `ubuntu-24.04` with OIDC R2 `mbx-public` instead of installing Nix,
rebuilding 1.5 GiB `cef-156.0.15`, and compiling 698 crates of `moq-studio`
just to execute one 0.026s test.

Non-goals: moving `v4l2loopback.yml` onto a container runner (it loads an
out-of-tree kernel module via DKMS and must stay on a VM runner), or changing
virtual camera behavior.

## Plan

Decided 2026-12-24 (maintainer, `/quest-plan`):

- ✅ Extract `rs/moq-studio-v4l2` as a tiny workspace crate (mirroring
  `rs/moq-studio-camera`) and run `v4l2loopback.yml` with OIDC `mbx` (rejected:
  keeping `v4l2.rs` inside `moq-studio`, which still compiles 698 crates cold
  whenever dependencies or `moq` bump).

Why this works without Nix:

- `rs/moq-studio/src/vcam/v4l2.rs` (182 LOC) only depends on `anyhow`,
  `kodecs-v4l` (pure Rust with checked-in `videodev2.h` bindings), and
  `moq-video` (with `default-features = false`, pure Rust `I420`/`Surface`). It
  links zero C libraries, no GUI, no wgpu, and no CEF.

Implementation steps:

1. **Create `rs/moq-studio-v4l2` (mirroring `rs/moq-studio-camera`):**
   - Add `"rs/moq-studio-v4l2"` to workspace `members` and
     `moq-studio-v4l2 = { path = "rs/moq-studio-v4l2" }` to
     `[workspace.dependencies]` in `Cargo.toml`.
   - Move `Loopback`, `devices`, `configure`, and the ignored
     `a_v4l2_app_reads_the_program` test from `rs/moq-studio/src/vcam/v4l2.rs`
     into `rs/moq-studio-v4l2/src/lib.rs` (expose `Loopback::open`, `name`,
     `write(&mut self, rgba: &[u8]) -> anyhow::Result<()>`).
   - Keep a thin `Sink` impl adapter in `rs/moq-studio/src/vcam/v4l2.rs` (or
     inline in `rs/moq-studio/src/vcam/mod.rs`) depending on `moq-studio-v4l2`
     under `[target.'cfg(target_os = "linux")'.dependencies]`, and remove
     direct `kodecs-v4l` from `rs/moq-studio/Cargo.toml` if unused elsewhere.
2. **Update `justfile:137` (`just v4l2loopback`):**
   - Run `cargo nextest run --locked -p moq-studio-v4l2 --run-ignored only`.
3. **Drop Nix and add OIDC `mbx` in `.github/workflows/v4l2loopback.yml`:**
   - Add job-level `permissions: { contents: read, id-token: write }` on
     `v4l2loopback.yml`'s job AND on every caller job (`nightly.yml`'s
     `v4l2loopback`, `release-checks.yml`'s `v4l2loopback`, and `release.yml`'s
     `release-checks`; keep workflow-level `contents: read`; `v4l2loopback.yml`
     is `workflow_call` only, never `pull_request`), and set `fetch-depth: 0` +
     `filter: blob:none` on checkout.
   - Remove `./.github/actions/nix` (or `kixel-ai/quest/.github/actions/setup-nix` if already migrated) and `nix develop`.
   - Install Rust from `rust-toolchain.toml` via pinned
     `dtolnay/rust-toolchain@29eef336d9b2848a0b548edc03f92a220660cdb8 # stable`
     (or `rustup` auto-install), `just` + `cargo-nextest` via pinned
     `taiki-e/install-action@4fead11d320dd82fe0017341561c0da863a5896b # v2.91.7`,
     and `mbx` via pinned
     `kixel-ai/quest/.github/actions/setup-mbx@30239851d8b882026a69ec22d2e0c68ed79b5d22 # v0.39.22`
     (`auth: oidc`).
   - Optimize `apt-get` (`Acquire::Languages=none`, DEP-11/CNF disabled) and
     overlap DKMS module install with toolchain/mbx setup if cleanly bounded,
     then run `just v4l2loopback`.

Validation: `quest gate nix develop --command just ci`, `cargo test --locked -p moq-studio-v4l2 --no-run`
(confirming tiny dep tree and fast cold build), `actionlint`,
`zizmor --offline .github`, and verify `a_v4l2_app_reads_the_program` on a host
or CI run with `v4l2loopback` loaded.

## Hosts

- linux - verifies Linux-only `moq-studio-v4l2` crate compilation and `just ci`

## Related

- [Zero-copy GPU virtual camera sinks on macOS and Linux](/quest/m1/perf/vcam-zero-copy-gpu.md) - will feed GPU-converted I420 frames into `Loopback` without per-frame allocations
