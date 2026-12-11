# [M] Simplify show storage to atomic show.toml and in-memory undo

## Goal

Show persistence writes `show.toml` atomically on edits and keeps undo/redo in
memory for the current session. Persisted `show.history.toml`, multi-studio
lockfiles (`.moq-studio.lock`, `.<show>.open`), external-edit polling and
conflict banners, concurrent stream-settings merging, and `earlier` show-rename
tracking are completely removed.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ simplify to atomic-write
`show.toml` and in-memory undo; drop `show.history.toml`, multi-studio
lockfiles, conflict UI, and `earlier` rename tracking (rejected: keeping
external-edit reload; keeping all). Persisted edit history breaks on every
scene-file schema change and two-studio lock/conflict machinery adds ~2k LOC
for an edge case almost no streamer hits.

- Simplify `rs/moq-studio/src/autosave.rs`, `rs/moq-studio/src/show.rs`,
  `rs/moq-studio/src/stream.rs`, and `rs/moq-studio/src/recent.rs`:
  - Keep undo/redo in memory only; delete `show.history.toml` read/write code.
  - Replace `.moq-studio.lock`, `.<show>.open`, external-edit polling, conflict
    banners (**Keep the studio's** / **Take the file's**), and concurrent
    stream-settings conflict merging with straightforward atomic file writes.
  - Drop `earlier` rename tracking from `show.stream.toml` (only existed for
    `REVIEW` recording matching).
  - Remove `same-file` from `rs/moq-studio/Cargo.toml` if no other caller
    remains.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
