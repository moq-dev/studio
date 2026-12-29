# [S] Fix documentation drift, pre-1.0 migration notes, and jpeg-encoder license notice

## Goal

Fix factual drift across `README.md`, `doc/`, `rs/moq-scene/README.md`, and
`rust-toolchain.toml`, strip pre-1.0 changelog/migration prose per `VISION.md`
("Studio is unreleased; prefer clean long-term shapes over legacy migrations"),
and resolve the stale `jpeg-encoder` license exception comment in `deny.toml`.

Non-goals: pruning harmless internal Rust helpers or changing runtime behavior.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

- **Focus on factual accuracy & compliance, not cosmetic code pruning:** ✅
  limit this cleanup quest to verified documentation errors, pre-1.0 migration
  noise, and the stale `deny.toml` `jpeg-encoder` notice (rejected: bundling
  gratuitous deletions of harmless internal helpers like `AudioCodec::ALL`,
  `PRESETS`, or `Room::leave` that carry zero bug or maintenance burden).

Implementation steps:

1. **Remove pre-1.0 migration prose and fix doc drift (`README.md`, `doc/`, `rs/moq-scene/README.md`, `rust-toolchain.toml`)**:
   - Delete pre-1.0 upgrade/changelog notes from `README.md:18-21` ("Remove
     calls to `set_layout_revision`", consolidating Rust embedding notes into
     one section), `README.md:82-85` (`[video.NAME]` migration guide),
     `README.md:143` ("Query tokens are no longer accepted."), and
     `doc/producer.md:26-27` ("Old `?token=` links no longer sign in.").
   - Update `doc/deployment.md:105` to match `README.md` / `CONTRIBUTING.md`
     for path-scoped `just ci` and `just ci --all`.
   - Update `doc/producer.md:88` (and `js/studio/src/producer/inspector.ts:391`)
     to document `Ctrl+Enter` / `Command+Enter` matching `js/studio/src/producer/fields.ts:123-124`.
   - Fix `doc/guests.md:49-58` to state that non-loopback `http://`
     `--join-page` URLs are rejected at startup (`rs/moq-studio/src/guests.rs:345`) and list
     `*` among forbidden guest name characters (`rs/moq-studio/src/guests.rs:607`).
   - Fix `rs/moq-scene/README.md:26` link text/target mismatch (`doc/scene-file.md`)
     and remove the stale `nix/overlay.nix` reference in `rust-toolchain.toml:6`.
2. **Fix stale `jpeg-encoder` license note and IJG notice (`deny.toml`)**:
   - Update `deny.toml:34-37`, which still claims Studio does not use
     `jpeg-encoder`, whereas `rs/moq-studio/Cargo.toml:35` directly depends on
     `jpeg-encoder = "0.7.1"` for `/preview/frame` and thumbnails (`engine.rs`).
     Ensure the required IJG attribution notice is documented/shipped per `#499`.

Validation: `just ci` passes (including `moq-scene --test docs`, `cargo deny`, and `quest check`), and every relative Markdown link and anchor resolves.
