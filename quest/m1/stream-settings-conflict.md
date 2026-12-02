# [S] Preserve concurrent edits when saving stream settings

## Goal

Saving `.stream.toml` from one Studio instance never silently overwrites
unrelated stream-setting edits saved by another instance since load: concurrent
non-overlapping field edits both survive, or a conflicting save reports an
error. Live-reloading `.stream.toml` across instances is a non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Keep concurrent multi-instance editing of the same show and protect
  `Stream::save` with a locked read-merge / conflict check (rejected: exclusive
  lock per open show).

Changes:
- In `rs/moq-studio/src/stream.rs:158-264`, serialize `.stream.toml` writes
  under a directory or per-file lock, re-read the on-disk `.stream.toml` before
  committing, and compare against the `Saved` snapshot loaded by this instance.
- Merge non-overlapping field changes onto the current on-disk state (and check
  credential changes before updating keyring entries) or return a clear
  conflict error when the same field changed concurrently.
- Add a regression test that loads the same show in two `Stream` instances,
  edits different fields in each, and verifies both edits survive (plus a
  same-field conflict test).

## Closes

- [#297](https://github.com/moq-dev/studio/issues/297)
