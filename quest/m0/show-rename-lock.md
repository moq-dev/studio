# [S] Refuse show rename while open elsewhere or over a dangling symlink

## Goal

Renaming a show refuses cleanly when another Studio instance currently has that
show open (preventing silent show forking via autosave recreation) and never
overwrites a dangling destination symlink. Live multi-window editing of the
same show stays supported.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Keep concurrent multi-instance editing of the same show and coordinate
  rename with a shared-open / exclusive-rename lock (rejected: exclusive lock
  per open show, which would drop `autosave.rs`'s live multi-window editing).

Changes:
- Hold a shared OS file lock (flock) on a per-show lock file while a show is
  open (not on the `.toml` inode, since atomic `persist()` replaces inodes).
- In `show::rename` (`rs/moq-studio/src/show.rs:367-455`), after acquiring
  `claim(dir)`, attempt a non-blocking exclusive lock on the show's lock file
  and return a clear user-facing error on contention instead of renaming out
  from under another instance's `Autosave`.
- Replace `exists(&to)?` with the existing `occupied(&to)?` helper
  (`show.rs:399-405,475-481`) so dangling destination symlinks are rejected
  while preserving case-only rename handling.
- Add tests for renaming while a second instance holds the shared lock and for
  renaming onto a dangling destination symlink on Unix.

## Closes

- [#298](https://github.com/moq-dev/studio/issues/298)
- [#300](https://github.com/moq-dev/studio/issues/300)
