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

Pull requests run no CI, so run `just ci` before pushing. The merge queue runs
it on each candidate before landing. The queue checks aarch64 Linux and builds
no packages. Run `just render-sw` for the software Vulkan compositor and
encoder probe, and run `just audit` for the RustSec and yanked-crate audit.
Changes under `js/studio` are built and deployed by the [Join page workflow](.github/workflows/join.yml)
from `main`.
For x86_64-specific changes, run `just ci` on an x86_64 Linux host too.

Queue the reviewed head with `/quest-merge` once the maintainer has approved
merging that PR.

# Nightly

[Nightly](.github/workflows/nightly.yml) runs daily at 06:37 UTC. Its only
suite is `render`, which runs the headless Linux `just render-sw` workflow when
its inputs changed since the last scheduled result. A skipped or cancelled
suite keeps its previous checkpoint. If nothing needs testing, the run cancels
itself. The batch summary lists the range and its PRs.

Use `gh workflow run nightly.yml --ref main -f measure=render` to measure the
software-render suite without recording a result. `-f measure=all` is an alias
for the same single suite. Measurements use a separate concurrency group and
never update the scheduled checkpoint.

Dispatching without `measure` runs a render batch even when `main` is unchanged,
but never updates the scheduled checkpoint. [Alert](.github/workflows/alert.yml)
reports Nightly and Audit failures on `main`, including manual batches;
measurement runs do not alert.

[Audit](.github/workflows/audit.yml) runs `just audit` on the same schedule in
a separate workflow, so a cancelled render run cannot hide a new RustSec
advisory or yanked crate. `just check-other` checks licenses, bans and sources
against [deny.toml](deny.toml).

# Releases

The headless binary and container image release workflow are planned after
the mixer and web studio work end to end. There are no desktop packaging or
installer workflows to run for this repository.

# Bumping moq

The `moq` submodule pins moq-dev/moq.
`just upgrade-moq` moves it to moq's latest `main` and refreshes `Cargo.lock`; land the bump as its own PR, fixing whatever the new moq API breaks in the same PR.
