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

1. **Split `README.md` into an outsider-first `README.md` + `doc/` (`README.md`, `doc/*.md`, `AGENTS.md`, `REVIEW.md`)**:
   - Design `README.md` for a brand-new creator with zero MoQ/Rust/Nix background
     (fitting concisely before the topic index):
     - Plain-English one-paragraph pitch (what Studio does, no protocol jargon).
     - Honest **Platform support matrix** upfront (Linux Flatpak, macOS Apple
       Silicon DMG, Windows, Source build) explicitly marking Hardware Encode,
       Browser Sources (`cef`), Virtual Camera, and Wayland/macOS permissions so
       no one discovers Flatpak lacks browser sources or Windows lacks virtual
       camera *after* installing.
     - **Install** (binary packages first; source build with the full working
       Linux feature set `--features capture,pipewire,vaapi,openh264` or
       `--features release,pipewire` rather than bare `capture,openh264`).
     - **First 5 minutes (local recording first)**: Launch -> add Camera/Screen
       from Quick Start -> verify Mic -> click **● REC** -> inspect saved file,
       so a new user succeeds before ever needing a relay.
     - **Going live**: brief 3-step summary linking to `doc/going-live.md`
       (including RTMP(S)/WHIP once
       [RTMP(S) and WHIP destinations](/quest/m0/destinations.md) lands, and
       how to get/run a MoQ relay).
     - **Documentation index** linking focused guides under `doc/`:
       - `doc/studio.md` (scenes, layers, audio, recording, shortcuts, virtual camera)
       - `doc/going-live.md` (destinations, MoQ relays, tokens, failover, preflight, health)
       - `doc/guests.md` (room keys, join links, host controls, guest greenroom)
       - `doc/scene-file.md` (`show.toml` reference and validated examples)
       - `doc/cli.md` (flags, environment variables, `moq-studio ctl`, headless mode)
       - `doc/troubleshooting.md` (Wayland portals, macOS permissions, Linux AppArmor/userns for CEF, missing Secret Service keyring, `v4l2loopback`)
       - `doc/development.md` (building from source, feature flags, Nix dev shell, `just ci`, packaging)
   - Fix verified factual drift currently in `README.md` while splitting:
     - `README.md:38`: source-build command (`--features capture,openh264`) omits
       `pipewire` (needed on Linux for Wayland screen/window picking, PipeWire
       cameras/audio, and PipeWire vcam) and `vaapi` (needed for Linux hardware
       encode on Intel/AMD GPUs).
     - `README.md:72-76`: omits that `pipewire` also enables PipeWire audio
       (`rs/moq-studio/Cargo.toml:30-32`) and separates Wayland screen picking
       12 lines later (`README.md:85-88`).
     - `README.md:63-64`: states fixed `--connect-bind` is refused when going
       live, whereas `rs/moq-studio/src/stream.rs:493` refuses a fixed port
       whenever both relay and failover are set (and `guests.rs:1070` refuses
       it for guests) even off air.
     - `README.md:57, 113`: calls the default recording folder `"Videos folder"`
       on all platforms, whereas macOS uses `~/Movies`.
     - `README.md:8-21`: omits that the Linux Flatpak currently ships without
       `cef` browser sources (and update the desktop-menu recording note once
       [Surface recording completion and failures and unlock Flatpak folder choice](/quest/m0/onboarding/recording-feedback-and-flatpak-folder.md)
       lands).
     - `README.md:94-95`: omits `--websocket-*`, `--completion`, and `MOQ_*`
       environment variable behavior.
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

## Related

- [Make first-launch, going live, recording, and troubleshooting self-explanatory](/quest/m0/onboarding/README.md) - pairs the outsider-first `README.md`/`doc/` split with the code-level onboarding fixes
