# [S] Parallelize release codegen-units and drop duplicate release macOS build

## Goal

Remove the single-core `codegen-units = 1` bottleneck left in
[`Cargo.toml`](/Cargo.toml)'s `[profile.release]` after switching to thin LTO,
and stop [`.github/workflows/release.yml`](/.github/workflows/release.yml) from
building the identical `macos-app` bundle twice per release or dry run.

Non-goals: changing thin LTO (`lto = "thin"`) or symbol stripping, or modifying
macOS signing/notarization steps.

## Plan

1. **Drop `codegen-units = 1` in `[profile.release]` (`Cargo.toml:128-133`):**
   - `Cargo.toml:128-131` moved from fat LTO to `lto = "thin"` to stay under the
     16 GiB RAM limit of `ubuntu-24.04-arm`, but left `codegen-units = 1`
     behind. In run `51602913141`, that forced single-core tails of 12m 17s on
     `macos-15` (out of 27m 39s), 6m 27s on Flatpak `x86_64` (out of 13m 26s),
     and 6m 47s on Flatpak `aarch64` (out of 13m 07s).
   - Remove `codegen-units = 1` (Cargo's release default `16`). Dispatch
     `flatpak.yml` and `macos.yml` on the PR branch to verify both build and
     smoke-test cleanly without exceeding 16 GiB RSS on `ubuntu-24.04-arm`; if
     `aarch64` RSS approaches the runner limit, step down to `codegen-units = 8`
     and record peak RSS and release binary size in `## Validation`.
2. **Eliminate duplicate `macos-app` job in `release.yml`:**
   - In both post-Dec-7 release dry runs (`47751867306`, `47757787021`),
     `release.yml` ran `macos.yml`'s `Bundle (arm64)` twice in parallel on
     identical code (37-40m each): once inside `release-checks` and once as
     `jobs.macos`.
   - Add a `skip_macos_app` boolean input (default `false`) to
     `.github/workflows/release-checks.yml` (`on.workflow_call.inputs`) and gate
     `jobs.macos-app` with `if: ${{ !inputs.skip_macos_app }}`.
   - Pass `skip_macos_app: true` from `.github/workflows/release.yml`'s
     `release-checks` call (`release.yml:55-59`).
3. **Document `secrets: inherit` for `zizmor` on `release.yml:68`:**
   - Keep `secrets: inherit` on `release.yml`'s `macos` call: the six `APPLE_*`
     secrets live in `macos.yml`'s `release` environment (not repository
     secrets), and commit `4553d73` (`#234`) specifically switched to
     `secrets: inherit` because explicit `${{ secrets.APPLE_* }}` forwarding
     from an environment-less caller job evaluates to empty.
   - Add a justified `# zizmor: ignore[secrets-inherit]` annotation with that
     reason on `release.yml:68` so `zizmor --offline .github` reports clean
     without breaking real signing.

Validation: `quest gate nix develop --command just ci`, `actionlint`,
`zizmor --offline .github`, plus live branch dispatches of `flatpak.yml`,
`macos.yml`, and `release.yml` (`dry_run=true`) confirming only one
`macos-app` bundle runs and both Flatpak arches stay well within memory.

## Related

- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - overall release-check wall-time target
