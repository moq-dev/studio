# Getting oriented

Start with the [README](README.md) for what the studio does and how to build it.
The repository does not load the Nix dev shell into AI agents, so start an agent from a shell that has it (`nix develop`, `direnv exec . <agent>`, or a shell with direnv's hook active after `direnv allow`) and its commands inherit the pinned tools.

# Commits

PRs into `main` are squash-merged, so the PR title becomes the commit subject in `git log`.

- Use conventional-commit subjects (`feat(scene): ...`, `fix: ...`, `chore: ...`, `docs: ...`).
  A PR that only adds or edits quests uses the `quest` type, with or without a scope (`quest: ...`, `quest(m0/ux): ...`).
- Never commit binaries or build artifacts. Keep other binary files, such as images and fixtures, under 500 KiB.

# PRs

Keep the body short and structured, not narrated.
A PR that only adds or edits quests follows the quest guide's format (`quest guide`) instead of these sections.
Every other PR has at least these sections:

- **Problem**: a summary of the problem and why this PR is needed.
- **Approach**: a summary of the approach taken to solve the problem.
- **Impact**: a bullet point for every user-visible change (flags, the scene file format, outputs). A breaking one says how to migrate, and the PR title marks it with `!` (`feat(studio)!: ...`).
- **Alternatives**: any alternative approaches considered.
- **Follow-ups**: any issues encountered or quests created.

# Landing

Pull requests run no CI, so run `just ci` before pushing. The merge queue runs it on each candidate before landing.
The queue checks aarch64 Linux only, and builds no packages. For x86_64-specific changes (such as x86_64 Nix hashes or drivers), run `just ci` on an x86_64 Linux host too. For a change to `packaging/`, `rs/moq-studio/build.rs`, `flatpak.yml`, `macos.yml`, `windows.yml`, `.github/actions/macos-bundle`, or `.github/actions/windows-installer`, dispatch the affected workflow on its branch (`gh workflow run flatpak.yml --ref <branch>`) before landing. Files both packages use, such as `packaging/recording.sh`, need both `flatpak.yml` and `macos.yml`.
`macos.yml`, `flatpak.yml`, and `windows.yml` build from source, as a release does. Their `-cached.yml` counterparts check the same packages through the shared compile cache. Only `main`'s nightly writes that cache.
`--ref` only accepts branches in this repository. For an outside contributor's fork PR, whoever lands it reviews the code first, pushes the reviewed head to a temporary branch here, and dispatches on that branch.
Queue the reviewed head with `/quest-merge` once the maintainer has approved merging that PR.

# Nightly

[Nightly](.github/workflows/nightly.yml) runs daily at 06:37 UTC. Each suite
compares its inputs with its last passing or failing scheduled run. A skipped
or cancelled suite keeps its previous checkpoint. If nothing needs testing,
the run cancels itself. The batch summary lists each range and its PRs.

A manual dispatch with no inputs runs all seven suites in batch mode, even on
an unchanged `main`. [Alert](.github/workflows/alert.yml) reports batch
failures on `main` for the whole run. Release checks test the candidate
independently.

Use `gh workflow run nightly.yml --ref main -f measure=all` to measure all
seven suites, or pass a comma-separated list such as `-f measure=render,windows`.
The suite IDs are `render`, `v4l2loopback`, `macos`, `windows`, `flatpak`,
`macos-app` and `windows-installer`. Measurements use a separate concurrency group and never alert.
Neither kind of manual run changes the schedule's checkpoints.

[Audit](.github/workflows/audit.yml) runs `just audit` on the same schedule
in a separate workflow so a cancelled batch cannot hide a new RustSec
advisory or yanked crate. Alert reports failures on `main`. `just check-other`
checks licenses, bans and sources against [deny.toml](deny.toml).

# Cutting a release

Bump the version in `rs/moq-studio/Cargo.toml`, land the bump, then dispatch
the [Release workflow](.github/workflows/release.yml) on `main`. It runs the
[release checks](.github/workflows/release-checks.yml) on the selected commit
including the same `just audit` as the scheduled run, and builds signed macOS
images in parallel. Sign uploads each verified image for a separate runner
to smoke-test without release credentials. Once the checks pass, Attest runs
on `main` in the protected `release` environment. It verifies the Flatpaks,
disk images and Windows installer and signs build provenance for them and `SHA256SUMS`.
Publish checks its download against the attested checksums before tagging
that commit and uploading the files in the protected `release` environment.

Dispatch with `dry_run` enabled to test the same dependencies, download, and
checksum generation and verification on a branch. It skips Attest and
Publish. It uses unsigned macOS images, a cached installer, cached Flatpaks and
read-only repository permissions. The Software render, macOS, v4l2loopback,
Windows, cached installer and cached Flatpak jobs also receive the OIDC permission their public
compile cache needs.

When adding a release artifact, wire its suite into the release checks, name
its artifact to match Publish's download pattern, and add its filenames to
the shared asset verification step. Update Nightly's suite inputs when changing
what a suite reads.

# Bumping moq

The `moq` submodule pins moq-dev/moq.
`just upgrade-moq` moves it to moq's latest `main` and refreshes `Cargo.lock`; land the bump as its own PR, fixing whatever the new moq API breaks in the same PR.
