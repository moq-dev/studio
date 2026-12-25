# [S] Nightly caches compiles through public mbx and runs shots in parallel

## Goal

Nightly's macOS and software-render suites compile through Quest's public mbx
cache on GitHub-hosted runners, and shots run in their own job, with before
and after times recorded.

## Plan

Baseline timings from Nightly run
[51602913141](https://github.com/moq-dev/studio/actions/runs/51602913141):

- [`.github/workflows/software-render.yml`](/.github/workflows/software-render.yml):
  43m52s total — `Render` took 1,332s (4 builds ~19m, tests <1m) and `Shots`
  took 1,275s, reusing `Render`'s build in 1.2s. Splitting `Render` and
  `Shots` into parallel jobs requires shared `mbx` caching so `Shots` does not
  recompile from scratch.
- [`.github/workflows/macos.yml`](/.github/workflows/macos.yml): 41m54s total
  (`Build` 1,670s + `Browser sources` 744s), compiling cold every night.
- [`.github/workflows/macos-check.yml`](/.github/workflows/macos-check.yml):
  41m49s total (~31 of 41m compiling), compiling cold every night.

Implementation:

- Wire `kixel-ai/quest/.github/actions/setup-mbx` with `auth: oidc` (pinned by
  SHA like the repo's other actions; `moq-dev/moq` uses the same action in
  `.github/actions/rust-cache/action.yml`) into `software-render.yml`,
  `macos-check.yml`, and a dedicated cached non-`ship` macOS bundle workflow
  called by `nightly.yml` and `release-checks.yml`. Quest's cache service
  (`packages/cache/src/mbx.ts`) supports GitHub-hosted runners and allows
  scheduled runs on protected `main` to write.
- Keep `macos.yml` strictly `contents: read` and uncached for `release.yml`'s
  `ship` and `ship-dry-run` calls because the public `mbx` cache is shared
  across public repositories, and GitHub validates reusable workflow job
  permissions statically across every job in a called file (including skipped
  ones). Putting the cached non-`ship` macOS bundle job in its own workflow
  file avoids forcing `release.yml`'s `macos` call to grant `id-token: write`
  to the shipped build.
- Split `software-render.yml` so `just render-sw` and `just shots` run as
  parallel jobs, both wired through `setup-mbx` (`auth: oidc`) so they share
  compiled crates instead of `Shots` rebuilding cold. Keep the AppArmor
  user-namespace profile setup in the `render` job (which runs browser tests);
  `shots` only runs `--features openh264`.
- Wiring `auth: oidc` adds `id-token: write` to the affected cached workflow
  jobs and the caller jobs that invoke them in `nightly.yml`,
  `release-checks.yml`, and `release.yml`'s `release-checks` job (keeping
  `contents: read`), while `release.yml`'s `macos` call stays `contents: read`
  only. Because adding `id-token: write` widens workflow token permissions,
  the implementation PR will need review and merge pick accordingly.
- Verify on the real surface: measure before and after job times across
  `software-render.yml`, the cached macOS bundle workflow, and
  `macos-check.yml`, confirm `mbx` remote hits on a warm run, and dispatch
  `Release` with `dry_run: true` to confirm `release.yml`'s `release-checks`
  job succeeds with `id-token: write` while `macos.yml` runs uncached with
  `contents: read` only.

## Closes

- [#411](https://github.com/moq-dev/studio/issues/411)

## Related

- [Nightly runs as a daily batch, scoped to what changed](/quest/m0/nightly-batch.md) - skipping unchanged nights belongs there, not here
- [Studio's release checks finish in about 20 minutes](/quest/m0/release-checks-fast.md) - self-hosted runners and suite sharding for release checks
