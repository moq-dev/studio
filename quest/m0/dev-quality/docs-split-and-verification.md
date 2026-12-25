# [M] Split monolithic README.md into doc/ and test-verify TOML and CLI flag docs

## Goal

[`README.md`](/README.md) is slimmed into a concise (~200-line) entry guide
(install, quickstart, build, links to topic docs under `doc/`), and
`just test-rust` automatically validates every fenced `toml` scene example in
`README.md`/`doc/` via `Collection::from_toml` + `Collection::validate()` and
verifies documented CLI flags stay synced with `usage-rs` (`Config`),
eliminating Studio's highest-churn merge hotspot and prose-vs-code drift.

Non-goals: deleting documentation for features slated for removal (handled by
each child of [Prune Studio to a lean m0](/quest/m0/prune/README.md) before
this quest splits the remaining docs).

## Plan

Decided 2026-12-25 (maintainer, `/quest-plan`):

- ✅ Split `README.md` into a slim entry guide + topic files under `doc/` AND
  add `just test-rust` verification of fenced TOML scene examples and
  `usage-rs` CLI flags (rejected: keeping a single `README.md` with tests only,
  which leaves `README.md` a single-file merge hotspot).

Why this matters:

- `README.md` is 2,518 lines long, touched in 138 of 379 commits (36.4% of all
  commits in the repo), carries 73 inline review comments (#3 file in the
  repo), and has 25 confirmed-fixed review defects where documented flags,
  scene-file schemas, or edge behaviors drifted from code (`#4`, `#17`, `#28`,
  `#31`, `#37`, `#38`, `#63`, `#71`, `#174`, `#191`, `#192`, `#194`, `#200`,
  `#218`, `#237`, `#240`, `#262`).
- Waiting on `quest/m0/prune/README.md` avoids merge conflicts with all 13
  pruning PRs that trim `README.md` and guarantees `doc/` is organized cleanly
  around the final lean `m0` surface.

Implementation steps:

1. **Split `README.md` into `README.md` + `doc/` (`README.md`, `doc/*.md`, `AGENTS.md`, `REVIEW.md`)**:
   - Keep `README.md` concise: what Studio is, platform install (Flatpak,
     macOS DMG, build from source), quickstart, and an index linking topic
     guides under `doc/` (e.g., `doc/studio.md`, `doc/scene-file.md`,
     `doc/destinations.md`, `doc/guests.md`, `doc/cli.md`, `doc/development.md`).
   - Update `AGENTS.md` and `REVIEW.md` references from `README.md` to
     `README.md`/`doc/` (keeping `AGENTS.md` concise).
2. **Add doc-TOML validation test (`rs/moq-scene`)**:
   - Add a `#[test]` in `moq-scene` that scans `README.md` and `doc/**/*.md`
     for fenced ```` ```toml ```` blocks tagged as scene examples (or every
     fenced `toml` block in `doc/scene-file.md` and opted-in blocks elsewhere,
     skipping explicitly marked non-scene config snippets like `stream.toml`),
     parses each with `Collection::from_toml`, and asserts
     `Collection::validate()` succeeds.
3. **Add CLI-flag sync test (`rs/moq-studio`)**:
   - Add a `#[test]` in `moq-studio` that inspects `Config`'s `usage-rs` spec
     (or `Config::usage()` / `--help` output) and asserts `doc/cli.md` (or the
     CLI section of `README.md`) matches every user-facing non-hidden flag and
     subcommand (or compares against a checked-in generated section with an
     update hint on mismatch) so flag additions, renames, or removals fail
     `just ci` until docs match.
4. **Verify internal doc links**:
   - Add a lightweight check (in the doc test or `just check`) asserting every
     relative markdown link between `README.md` and `doc/*.md` resolves to an
     existing file and heading anchor.

Validation: `just ci` passes; intentionally breaking a TOML field or adding an
undocumented CLI flag fails `just test-rust` cleanly with an actionable error.

## Required

- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - removes cut features from `README.md` first so `doc/` splits only the lean `m0` surface without conflicting with all 13 prune PRs
