# [M] Split monolithic README.md into doc/ and verify TOML scene examples

## Goal

[`README.md`](/README.md) is slimmed into a concise (~200-line) entry guide
(install, quickstart, build, links to topic docs under `doc/`), and
`just test-rust` validates every fenced `toml` scene example in
`README.md`/`doc/` via `Collection::from_toml` + `Collection::validate()`,
eliminating Studio's highest-churn merge hotspot and scene-schema doc drift.

Non-goals: deleting documentation for features slated for removal (handled by
each child of [Prune Studio to a lean m0](/quest/m0/prune/README.md) before
this quest splits the remaining docs), or building custom markdown
heading-anchor checkers and CLI prose diff harnesses (dropped as
over-hardening).

## Plan

Decided 2026-12-25 (maintainer `/quest-plan`, trimmed 2026-12-26):

- ✅ Split `README.md` into a slim entry guide + topic files under `doc/` and
  validate fenced TOML scene examples in `just test-rust` (rejected: keeping a
  single 2,500-line `README.md`; building custom markdown link/anchor and CLI
  prose diff checkers).

Why this matters:

- `README.md` is 2,518 lines long, touched in 138 of 379 commits (36.4% of all
  commits in the repo), and has 25 confirmed-fixed review defects where
  documented flags or scene-file schemas drifted from code.
- Waiting on `quest/m0/prune/README.md` avoids merge conflicts with pruning PRs
  and ensures `doc/` is organized cleanly around the lean `m0` surface.

Implementation steps:

1. **Split `README.md` into an outsider-first `README.md` + `doc/` (`README.md`, `doc/*.md`, `AGENTS.md`, `REVIEW.md`)**:
   - Design `README.md` for a brand-new creator with zero MoQ/Rust/Nix
     background:
     - Plain-English one-paragraph pitch.
     - Honest **Platform support matrix** upfront (Linux Flatpak, macOS Apple
       Silicon DMG, Windows, Source build) explicitly noting Hardware Encode,
       Browser Sources (`cef`), and Virtual Camera support.
     - **Install** (binary packages first; Linux source build with
       `--features capture,pipewire,vaapi,openh264` rather than omitting
       `pipewire`/`vaapi`).
     - **First 5 minutes (local recording first)** and a brief **Going live**
       summary linking to `doc/going-live.md`.
     - **Documentation index** linking focused guides under `doc/`:
       - `doc/studio.md` (scenes, layers, audio, recording, shortcuts, virtual camera)
       - `doc/going-live.md` (destinations, MoQ relays, tokens, failover, preflight, health)
       - `doc/guests.md` (room keys, join links, host controls, guest greenroom)
       - `doc/scene-file.md` (`show.toml` reference and validated examples)
       - `doc/cli.md` (flags, environment variables, `moq-studio ctl`, headless mode)
       - `doc/troubleshooting.md` (Wayland portals, macOS permissions, Linux AppArmor for CEF, missing keyring, `v4l2loopback`)
       - `doc/development.md` (building from source, feature flags, Nix dev shell, `just ci`, packaging)
   - Fix verified factual drift currently in `README.md` while splitting:
     - `README.md:38`: include `pipewire` and `vaapi` in the Linux source-build
       command.
     - `README.md:72-76`: note that `pipewire` enables PipeWire audio as well
       as video/Wayland capture.
     - `README.md:63-64`: clarify fixed `--connect-bind` is refused whenever
       both relay and failover (or guests) are configured, even off air.
     - `README.md:57, 113`: name `~/Movies` on macOS alongside `Videos` on
       Linux/Windows.
     - `README.md:8-21`: note that the Linux Flatpak ships without `cef`
       browser sources.
   - Update `AGENTS.md` and `REVIEW.md` references from `README.md` to
     `README.md`/`doc/` (and drop the stale `"and wasm"` mention in
     `AGENTS.md:6`).
2. **Add doc-TOML validation test (`rs/moq-scene`)**:
   - Add a `#[test]` in `moq-scene` that scans `README.md` and `doc/**/*.md`
     for fenced ```` ```toml ```` scene examples (skipping explicitly marked
     non-scene snippets like `stream.toml`), parses each with
     `Collection::from_toml`, and asserts `Collection::validate()` succeeds.

Validation: `just ci` passes; intentionally breaking a documented scene TOML
field fails `just test-rust` cleanly.

## Required

- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - removes cut features from `README.md` first so `doc/` splits only the lean `m0` surface without conflicting with prune PRs

## Related

- [Make first-launch, going live, recording, and troubleshooting self-explanatory](/quest/m0/onboarding/README.md) - pairs the outsider-first `README.md`/`doc/` split with the code-level onboarding fixes
