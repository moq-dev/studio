# [M] Simplify show storage to atomic show.toml and in-memory undo

## Goal

Show persistence writes `show.toml` atomically on edits, keeps undo/redo in
memory for the current session, and prevents silent clobbering via a
single-writer advisory lock plus a pre-write check that refuses to overwrite a
`show.toml` modified externally since Studio loaded or last wrote it.
Persisted `show.history.toml`, folder locks (`.moq-studio.lock`), background
external-edit polling, conflict-merge UI, concurrent stream-settings merging,
and `earlier` show-rename tracking are completely removed.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ simplify to atomic-write
`show.toml` and in-memory undo; drop `show.history.toml`, multi-studio
conflict/merge machinery, external-edit polling, and `earlier` rename tracking
(rejected: keeping external-edit reload; keeping all). Persisted edit history
breaks on every scene-file schema change and two-studio reconciliation adds
~2k LOC for an edge case almost no streamer hits.

- Simplify `rs/moq-studio/src/autosave.rs`, `rs/moq-studio/src/show.rs`,
  `rs/moq-studio/src/stream.rs`, and `rs/moq-studio/src/recent.rs`:
  - Keep undo/redo in memory only; delete `show.history.toml` read/write code.
  - Keep a minimal single-writer guard so launching a second Studio instance
    (which reopens the last show) refuses to write to a show already open
    elsewhere (or opens it read-only), and keep a lightweight pre-write
    comparison (content hash or mtime) that refuses to overwrite `show.toml`
    if it changed on disk outside Studio since it was loaded or last saved.
  - Delete folder locks (`.moq-studio.lock`), background file polling,
    external-reload and conflict-resolution banners (**Keep the studio's** /
    **Take the file's**), and concurrent stream-settings conflict merging.
  - Drop `earlier` rename tracking from `show.stream.toml` (only existed for
    `REVIEW` recording matching).
  - Remove `same-file` from `rs/moq-studio/Cargo.toml` if no other caller
    remains.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
