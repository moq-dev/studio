# [S] Slim CI to headless Linux/JS and finish MoQ Studio rebrand

## Goal

Finish slimming `.github/` and `CONTRIBUTING.md` down to a fast headless
Linux/JS CI suite (`render-sw`, `audit`, `join.yml`, and `queue.yml`), and
complete the rebrand from `kixel.live Studio` / `live.kixel.studio` to
**MoQ Studio** / **`dev.moq.studio`** across all remaining repository files.

Non-goals: building new release installers (the headless binary and container
image release workflow can be added after `m0` works end-to-end) or rewriting
the full `README.md` (owned by
[Write outsider-first README and doc/ with verified TOML examples](/quest/m0/docs-and-examples.md)).

## Plan

Implementation steps:

1. **Finish headless CI hygiene and `CONTRIBUTING.md` (`#411`)**:
   - Verify `.github/workflows/nightly.yml` and
     `.github/workflows/software-render.yml` run only headless Linux
     `render-sw` and web checks with no leftover desktop/packaging references
     or stale suite filters.
   - Update `CONTRIBUTING.md` to match the slimmed headless CI and drop
     retired desktop packaging/release instructions.
2. **Finish the MoQ Studio rebrand (`#471`)**:
   - Replace remaining `kixel.live Studio` / `live.kixel.studio` strings across
     `AGENTS.md`, `flake.nix`, `js/join/package.json`, `README.md`, and
     remaining Rust crate descriptions/comments with **MoQ Studio** /
     **`dev.moq.studio`** (leaving `kixel-ai/quest` / `nix.kixel.quest` /
     `alerts.kixel.quest` infrastructure URLs untouched).
3. **Verify**:
   - `git grep -n 'kixel\.live\|live\.kixel'` returns zero hits.
   - `just check`, `actionlint`, and `zizmor --offline .github` pass cleanly.

## Required

- [Delete native egui app, vcam crates, packaging, and desktop dependencies](/quest/m0/retire-desktop/delete-desktop-app.md) - deletes `packaging/`, `rs/moq-studio-camera`, desktop `build.rs`/`vcam`, and desktop packaging workflows so `git grep` for `kixel.live`/`live.kixel` can reach zero hits
- [Drop CEF, OS capture, grants, and per-source tracks from moq-scene](/quest/m0/scene/drop-cef-capture-and-publish.md) - removes the `live.kixel.studio` identifier in `rs/moq-scene/src/publish.rs`

## Closes

- [#411](https://github.com/moq-dev/studio/issues/411)
- [#471](https://github.com/moq-dev/studio/issues/471)
