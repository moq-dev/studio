# Contributing

## Getting oriented

Start with the [README](README.md) for architecture, build steps, and usage.
The repository does not load the Nix dev shell into AI agents automatically, so
start an agent from a shell that already has it (`nix develop`,
`direnv exec . <agent>`, or a shell with direnv's hook active after
`direnv allow`) so commands inherit the pinned tools.

## Commits

PRs into `main` are squash-merged, so the PR title becomes the commit subject
in `git log`.

- Use conventional-commit subjects (`feat(scene): ...`, `fix: ...`,
  `chore: ...`, `docs: ...`). A PR that only adds or edits quests uses the
  `quest` type (`quest: ...`, `quest(m0/ux): ...`).
- Never commit binaries or build artifacts. Keep other binary files (images,
  test fixtures) under 500 KiB.

## Pull requests

Keep the body short and structured, not narrated. A PR that only adds or edits
quests follows `quest guide` instead of these sections. Every other PR includes:

- **Problem**: why this PR is needed.
- **Approach**: how the change solves it.
- **Impact**: a bullet for every user-visible change (flags, API, web controls,
  scene file format, outputs). Breaking changes state how to migrate and mark
  the PR title with `!` (`feat(studio)!: ...`). Update `README.md` and `doc/`
  in the same PR when user-facing behavior changes.
- **Alternatives**: other approaches considered.
- **Follow-ups**: issues encountered or quests created.

## Local checks and landing

Pull requests run no CI. `just ci` runs the affected Quest gate tasks, while
`just ci --all` runs the complete gate. Use `quest test --tier gate` when
validating a path-scoped change directly, and wrap CPU-heavy commands with
`quest gate -- ...` when several agents share a host. Run `just ci` before
pushing (`just fix` applies formatters). The
[merge queue](.github/workflows/queue.yml) runs the selected gate tasks
uncached on aarch64 Linux for each candidate before landing and builds no
packages. On Linux, changes to Rust or render inputs also gate on
`just render-sw` using Lavapipe. Nightly exercises the same suite on x86_64.
Run `just audit` for RustSec advisories and yanked crates. For x86_64-specific
changes, run `just ci` on an x86_64 Linux host too.

Use `Gpu::noop()` in studio tests that need no pixels. `just test-rust`
and the Rust gate enforce kio lock ordering and reject host timers and wall
reads. Use a manual clock or paused Tokio for time-dependent tests, and call
`kio::clock::host_time()` for real sockets. The software Vulkan suite checks
lock ordering while the devices and encoders run in real time.

The mixer performance harness exercises the production compositor and export
path for 1, 4, and 12 video sources. Run it with
`cargo bench --locked -p moq-studio --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer`,
or use `swole bench -- --features moq-studio/mixer-bench,moq-studio/openh264 --bench mixer`
for release-style timing. On Lavapipe, select the pinned ICD with
`VK_DRIVER_FILES="$MESA_LVP_ICD"`. Compare frame-time p50/p95/p99, GPU copies,
scene/studio/exporter/readback submit counts, total submits, and encoder load across
the same source count. Hardware GPU measurements are separate from software
Vulkan measurements.

Changes under `js/studio` are built and deployed to GitHub Pages by the
[Join page workflow](.github/workflows/join.yml) from `main`.

Queue a reviewed head with `/quest-merge` once the maintainer approves merging.

## Nightly and alerts

[Nightly](.github/workflows/nightly.yml) runs daily at 06:37 UTC. Its only
suite is `render`, which runs the headless Linux `just render-sw`
[workflow](.github/workflows/software-render.yml) when its inputs changed since
the last scheduled result. A skipped or cancelled suite keeps its previous
checkpoint; if nothing needs testing, the run cancels itself.

- Measure without updating the checkpoint:
  `gh workflow run nightly.yml --ref main -f measure=render` (or `-f measure=all`).
- Force a batch run when `main` is unchanged: dispatch `nightly.yml` without
  `measure` (does not update the scheduled checkpoint).

[Audit](.github/workflows/audit.yml) runs `just audit` on the same schedule in
a separate workflow so a cancelled render run cannot hide a new advisory or
yanked crate. `just check-other` checks licenses, bans, and sources against
[deny.toml](deny.toml).

[Alert](.github/workflows/alert.yml) reports failures on `main` from `Audit`,
`Join page`, `Nightly` (excluding measurement runs), and `Nix cache`.

## Releases

Headless binary and container image release workflows are planned after the
mixer and web studio stabilize end to end. There are no desktop packaging or
installer workflows in this repository.

## Bumping `moq`

The `moq` submodule pins `moq-dev/moq` (always on its `main` branch; never edit
`moq/` directly here). `just upgrade-moq` advances the submodule and refreshes
`Cargo.lock` and `bun.lock`. Land each bump as its own PR, fixing any API
breakage in the same PR.
