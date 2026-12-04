# [XS] Give each marker session a unique sidecar filename

## Goal

Two Studio instances opened on the same show within the same second write and
clear their own marker sidecar files without overwriting or deleting each
other's markers.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Keep concurrent multi-instance editing of the same show and give each
  marker session a unique filename (rejected: exclusive lock per open show).

Changes:
- In `rs/moq-studio/src/markers.rs:78-89,239-258`, include a unique per-session
  token in the sidecar filename (or claim a unique filename on first save and
  retain ownership even after clearing the last marker) so two sessions started
  in the same second cannot collide on `<show> <stamp>.markers.toml`.
- Add a unit test opening two `Markers` sessions at the same timestamp,
  writing in both, and clearing one without affecting the other.

## Closes

- [#299](https://github.com/moq-dev/studio/issues/299)
