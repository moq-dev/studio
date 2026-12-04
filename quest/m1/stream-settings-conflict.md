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
  committing, and compare against the `Saved` snapshot loaded by this instance
  (preserving fields such as `earlier` that `show::rename` writes; concurrent
  rename while open is refused through `rs/moq-studio/src/inuse.rs`'s
  per-show lock; each open window holds that shared, so a save lock reuses
  the helper keyed to the `.stream.toml` file instead).
- Merge non-overlapping field changes onto the current on-disk state (and check
  credential changes before updating keyring entries) or return a clear
  conflict error when the same field changed concurrently.
- Before committing a merged save under the lock:
  - Validate guest settings against the merged relay whenever the save edits
    guest settings or the merge changes effective room inputs or relay (so a
    guest room with a key scoped to a stale relay is rejected, while unrelated
    edits such as changing the recordings folder still save when the existing
    guest configuration is unchanged).
  - If the merged settings change the effective recordings folder for this
    instance, run the move through `Recorder::moving` before committing and
    reject the save if the recorder cannot move, so the running recorder does
    not keep writing to the old folder.
- Add a regression test that loads the same show in two `Stream` instances,
  edits different fields in each, and verifies both edits survive (plus
  same-field conflict, stale-relay guest validation, and merged recordings
  folder move tests).

## Closes

- [#297](https://github.com/moq-dev/studio/issues/297)
