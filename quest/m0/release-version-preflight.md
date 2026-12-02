# [XS] Reject an already-used release version before building and signing

## Goal

Dispatching `.github/workflows/release.yml` fails in a fast read-only preflight
job if the version in `rs/moq-studio/Cargo.toml` already has a git tag or
GitHub release, before allocating Flatpak or macOS build and signing runners,
and keeps a publish-time guard against attaching to a pre-existing tag.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Add a cheap read-only version preflight job before packaging and signing
  in `release.yml`.

Changes:
- Add a fast read-only `preflight` job to `.github/workflows/release.yml` that
  reads `version` from `rs/moq-studio/Cargo.toml`, checks that neither tag
  `v$version` nor its GitHub release already exists, and outputs the version
  and commit SHA for downstream jobs.
- Gate the `flatpak` and `macos` jobs (or `release-checks` once
  [moq-dev/studio#292](https://github.com/moq-dev/studio/pull/292) lands) on
  `preflight`.
- In `publish`, keep the check that tag `v$version` does not exist before
  calling `gh release create` (since `gh release create --target` silently
  attaches to an existing tag).
- Verify on a branch dispatch against the already-published `0.0.1` version
  that the workflow fails in preflight without starting `flatpak` or `macos`.

## Closes

- [#311](https://github.com/moq-dev/studio/issues/311)
