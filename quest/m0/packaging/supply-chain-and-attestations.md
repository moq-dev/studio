# [S] Enforce cargo-deny policy, nightly advisories, and release checksums/attestations

## Goal

Enforce Cargo license, ban, and source policy via a root `deny.toml` wired into
`just check-other` (`cargo deny --locked check licenses bans sources`),
check RustSec advisories nightly in `.github/workflows/nightly.yml` so
time-based advisories never break PRs, and publish `SHA256SUMS` plus SLSA
build-provenance attestations (`actions/attest`) for every release asset in
`.github/workflows/release.yml`.

Non-goals: running online RustSec advisory checks inside `just ci` or
`check-rust` (`check-rust` stays Nix-free for native Windows CI, and advisories
are time-based rather than diff-based); removing the `moq-dev/wgpu` or
`anomalyco/rune` git dependencies (tracked separately); or GPG-signing Flatpak
bundles.

## Plan

Decided 2026-12-26 (triage of `#464`): ✅ combine `deny.toml`, nightly
advisories, `SHA256SUMS`, and `actions/attest` into one `[S]` quest modeled on
`moq-dev/moq` (rejected: fixing inline during triage; splitting `deny.toml` and
release attestations into two quests).

Triage notes against `#464`: `Cargo.lock` on `main` resolves ~866 packages (not
958); `stylo`, `cssparser`, `selectors`, `app_units`, `to_shmem`, and `uluru`
were already removed by PR `#448` (dropping Blitz). Only two git sources remain:
`https://github.com/moq-dev/wgpu` and `https://github.com/anomalyco/rune` (with
`anomalyco/rune` removed once PR `#446` merges).

Implementation steps:

1. **Add root `deny.toml` modeled on `moq/deny.toml`**:
   - Set `[graph] all-features = true`.
   - Under `[advisories]`: `version = 2`, `yanked = "deny"`, and only documented
     `ignore` entries verified necessary for Studio's current `Cargo.lock`
     (referencing upstream `moq/deny.toml` rationale where inherited).
   - Under `[licenses]`: `version = 2`, `confidence-threshold = 0.9`, and an
     explicit allowlist modeled on `moq/deny.toml` (covering `MPL-2.0` for
     remaining crates such as `symphonia-*` / `option-ext` if still present,
     and scoped `exceptions` only where needed, such as `epaint_default_fonts`).
   - Under `[bans]`: `multiple-versions = "warn"`, `wildcards = "deny"`,
     `allow-wildcard-paths = true`.
   - Under `[sources]`: `unknown-registry = "deny"`, `unknown-git = "deny"`,
     `allow-registry = ["https://github.com/rust-lang/crates.io-index"]`, and
     `allow-git = ["https://github.com/moq-dev/wgpu"]` (also allow
     `"https://github.com/anomalyco/rune"` only if PR `#446` is still unmerged
     when this quest runs, with a comment to drop it once `#446` lands).
2. **Wire policy checks into `justfile`**:
   - Add `cargo deny --locked check licenses bans sources` to `check-other`
     (NOT `check-rust`, which stays Nix-free for native Windows CI;
     `cargo-deny` is already installed in `flake.nix:222`). Omit `--offline`
     because `cargo-deny` resolves the cross-platform crate graph from
     `Cargo.lock` (so Windows/macOS crates not yet cached on Linux runners may
     need to be fetched); omitting `advisories` keeps RustSec advisory DB
     checks out of `check-other`.
   - Add a `just audit` recipe running `cargo deny --locked check advisories`
     for nightly and manual runs.
3. **Add nightly RustSec advisory job (`.github/workflows/nightly.yml`)**:
   - Mirror `moq/.github/workflows/nightly.yml`'s `Audit` job so newly
     published advisories surface nightly without breaking unrelated PRs.
   - Keep job permissions minimal (`contents: read`) and run
     `cargo deny --locked check advisories`.
4. **Add `SHA256SUMS` and build-provenance attestations (`.github/workflows/release.yml`)**:
   - In the shared anchored verification/packaging steps run by both `publish`
     and `dry-run` (around `release.yml:112-151`), generate `dist/SHA256SUMS`
     over the sorted release assets (with `sha256sum` run inside `dist/` so
     filenames are bare basenames) and verify `sha256sum -c SHA256SUMS` so dry
     runs exercise checksum generation and validation.
   - Add a dedicated `attest` job mirroring
     `moq/.github/workflows/release-binary.yml:242-269`:
     - `needs: [preflight, release-checks, macos]`
     - `if: ${{ !inputs.dry_run }}`
     - `permissions: { contents: read, id-token: write, attestations: write }`
       so `id-token: write` and `attestations: write` stay strictly off
       `publish` (which holds `contents: write`) and off build jobs.
     - Download `{flatpak,macos}-*` into `dist`, run `*verify-assets`, and run
       `actions/attest` pinned by full commit SHA
       (`1e69f48acb82d1966a394da916b4c1698aa569d6 # v4.2.2`, matching
       `moq/.github/workflows/release-binary.yml:267`) with
       `subject-path: dist/*`.
   - Update `publish` to `needs: [preflight, release-checks, macos, attest]` so
     `gh release create` uploads every asset plus `dist/SHA256SUMS` only after
     attestations succeed.
5. **Validate**:
   - Run `just ci` (verifying `cargo deny --locked check licenses bans sources`
     and `actionlint`), `just audit` (`cargo deny --locked check advisories`),
     and `zizmor --offline .github` if available.
   - Dispatch `release.yml` with `dry_run=true` on the PR branch to verify
     `SHA256SUMS` generation and verification end to end.

## Hosts

- nix - runs `cargo-deny` from `flake.nix` inside `just check-other`

## Closes

- [#464](https://github.com/moq-dev/studio/issues/464)

## Related

- [Parallelize release codegen-units and drop duplicate release macOS build](/quest/m0/ci-speed/release-codegen-and-dedup.md) - open PR `#480` edits `.github/workflows/release.yml`
- [Enable OIDC mbx and Flathub SDK caching on hosted Windows and Flatpak jobs](/quest/m0/ci-speed/hosted-windows-and-flatpak-mbx.md) - open PR `#481` edits `.github/workflows/nightly.yml` and `.github/workflows/release.yml`
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - open PR `#446` removes the `anomalyco/rune` git dependency
