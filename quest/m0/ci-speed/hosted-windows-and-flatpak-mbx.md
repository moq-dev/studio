# [M] Enable OIDC mbx and Flathub SDK caching on hosted Windows and Flatpak jobs

## Goal

Cut warm hosted build times on
[`.github/workflows/windows-build.yml`](/.github/workflows/windows-build.yml)
(12.8m -> ~2.5-3.5m) and
[`.github/workflows/flatpak.yml`](/.github/workflows/flatpak.yml) (18.9m x86_64
/ 16.5m aarch64 -> ~4-6m each) using OIDC R2 `mbx-public` and Flathub SDK
caching, while keeping shipped `release.yml` Flatpak bundles compiled from
source without `mbx`.

Non-goals: moving `flatpak.yml` to self-hosted `nspawn` runners (impossible:
`nspawn` blocks `bwrap`'s `unshare --mount-proc`), moving `windows-build.yml`
to the `windows` PC (tracked in
[release-checks-fast](/quest/m0/release-checks-fast.md)), or changing the
Flatpak runtime version (`org.freedesktop.Platform//26.08`).

## Plan

Decided 2026-12-24 (maintainer, `/quest-plan`):

- ✅ Use OIDC R2 `mbx-public` on nightly, dry-run, and check workflows only;
  keep shipped `release.yml` Flatpak bundles (`mode == 'release'`) built from
  source without `mbx`, matching `moq-dev/moq`'s supply-chain boundary
  (rejected: allowing `mbx-public` on shipped release bundles).
- ✅ Wire static OIDC `mbx` into `flatpak-builder` + cache Flathub SDK, with a
  clean fallback to `actions/cache` on `CARGO_HOME`/`target/` inside
  `--state-dir` if `bwrap` blocks static `mbx` or OIDC forwarding (rejected:
  skipping `mbx`-in-`bwrap` up front).
- ✅ Keep shipped `flatpak.yml` strictly `contents: read` by moving shared
  Flatpak build/install/smoke steps into `.github/actions/flatpak-bundle` and
  putting the OIDC-cached non-shipped job in
  `.github/workflows/flatpak-cached.yml` (rejected: adding `id-token: write` to
  `flatpak.yml`, because GitHub validates reusable-workflow permissions
  statically across all jobs in a file).

Implementation steps:

1. **OIDC `mbx` on `windows-build.yml` (`windows-build.yml:17-33`):**
   - Add job-level `permissions: { contents: read, id-token: write }` on
     `windows-build.yml`'s `windows` job and on its caller jobs
     (`nightly.yml`'s `windows`, `release-checks.yml`'s `windows`, and
     `release.yml`'s `release-checks`; keep workflow-level `contents: read`;
     `windows-build.yml` is `workflow_call` only, never `pull_request`).
   - Set `fetch-depth: 0` + `filter: blob:none` on checkout, and add pinned
     `kixel-ai/quest/.github/actions/setup-mbx@30239851d8b882026a69ec22d2e0c68ed79b5d22 # v0.39.22`
     (`auth: oidc`) before `cargo build`.
2. **Isolate OIDC `mbx` in `flatpak-cached.yml` via `.github/actions/flatpak-bundle`:**
   - Extract the shared Flatpak `apt-get`, Flathub SDK cache, `flatpak-builder`,
     `flatpak build-bundle`, `flatpak install`, and `packaging/flatpak/smoke.sh`
     steps into a local composite action `.github/actions/flatpak-bundle`
     (accepting `arch` and `use_mbx` inputs).
   - Keep `.github/workflows/flatpak.yml` strictly `contents: read` (no
     `id-token: write`, `use_mbx: false`, keeping its `jobs.bundle.strategy.matrix`
     for `release.yml`'s asset verifier) for shipped releases and uncached
     `workflow_dispatch`.
   - Add `.github/workflows/flatpak-cached.yml` (`workflow_call` +
     `workflow_dispatch`, job `permissions: { contents: read, id-token: write }`,
     checkout `fetch-depth: 0` + `filter: blob:none`, pinned `setup-mbx` with
     `auth: oidc`, then `./.github/actions/flatpak-bundle` with `use_mbx: true`
     and artifact upload).
   - Update `nightly.yml`'s `flatpak` to call `./.github/workflows/flatpak-cached.yml`
     (with `permissions: { contents: read, id-token: write }`).
   - In `release-checks.yml`, keep `jobs.flatpak` calling
     `./.github/workflows/flatpak.yml` (`if: ${{ inputs.mode == 'release' }}`,
     `contents: read`) and add `jobs.flatpak-cached` calling
     `./.github/workflows/flatpak-cached.yml`
     (`if: ${{ inputs.mode != 'release' }}`,
     `permissions: { contents: read, id-token: write }`) so shipped releases
     build Flatpaks from source with zero OIDC permission while dry runs run
     cached.
3. **Cache Flathub SDK (cached runs only) and optimize `apt-get` in `.github/actions/flatpak-bundle`:**
   - Pass `-o Acquire::Languages=none -o Acquire::GzipIndexes=true` (and
     disable DEP-11/CNF metadata, per `t3code/.github/workflows/ci.yml:189-215`)
     to `apt-get update` / `install`.
   - Do **not** restore or save any `actions/cache` entry in shipped
     `flatpak.yml` (`use_mbx == 'false'`), keeping shipped bundles strictly
     isolated from cached runs.
   - When `use_mbx == 'true'` (`flatpak-cached.yml`), use
     `actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0`
     for `~/.local/share/flatpak` (keyed by
     `flatpak-sdk-${{ inputs.arch }}-${{ hashFiles('packaging/flatpak/live.kixel.studio.yml') }}`),
     explicitly install only the upstream Flathub runtime + `rust-stable` +
     `llvm22` SDK extensions (`flatpak install --user -y --noninteractive flathub ...`),
     and call `actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0`
     **immediately after SDK install and before `flatpak-builder` or
     `flatpak install --user` on `live.kixel.studio`**. That prevents the
     saved cache from ever holding compiled studio bundles or post-build
     mutations while saving ~60-70s/leg on warm runs.
4. **Wire static `mbx` into `flatpak-builder` (`packaging/flatpak/live.kixel.studio.yml`):**
   - When `use_mbx == 'true'`, verify whether the `mbx` binary installed by
     `setup-mbx` is statically linked (or glibc-compatible with
     `org.freedesktop.Platform//26.08`), and expose the `mbx` binary, config,
     and OIDC token env into `flatpak-builder` (`--env` / `--filesystem`
     alongside existing `--share=network`) so `cargo build` inside the sandbox
     uses `RUSTC_WRAPPER`.
   - If `bwrap` or ABI constraints prevent `mbx` from running cleanly inside
     `flatpak-builder`, fall back to caching `CARGO_HOME` + `target/` mounted
     into the build via `actions/cache` (only when `use_mbx == 'true'`) and
     document the observed blocker in the PR.

Validation: `actionlint`, `zizmor --offline .github`, two consecutive branch
dispatches of `flatpak-cached.yml` (verifying cold -> warm speedup and passing
`packaging/flatpak/smoke.sh` on both `x86_64` and `aarch64`), plus a
`release.yml` `dry_run=true` branch dispatch confirming static permission
validation passes for `release.yml -> release-checks.yml -> windows-build.yml`
and `flatpak-cached.yml`.

## Related

- [Parallelize release codegen-units and drop duplicate release macOS build](/quest/m0/ci-speed/release-codegen-and-dedup.md) - cuts the 6.5m single-core tail inside both Flatpak builds
- [Close feature-matrix, Windows CI, and ignored-test filter blind spots](/quest/m0/dev-quality/ci-feature-and-windows-checks.md) - upgrades `windows-build.yml` from `cargo build` to `just check-rust && just test-rust`
- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - tracks future `public-windows` runner on the `windows` PC
