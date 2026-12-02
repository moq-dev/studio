# [XS] Keep the guest invite across reload after leave and rejoin

## Goal

Reloading the guest join tab after clicking Join, Leave, and Join again keeps
the invite in `sessionStorage` so the guest stays able to rejoin without
re-opening the host link, while reloading while Left still clears it.
Persisting invites across closed tabs or adding a browser E2E harness is a
non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Persist the link back to `sessionStorage` on `#join` and cover with Bun
  unit tests (rejected: building a full real-browser harness for this bug).

Changes:
- In `js/join/src/index.ts:121-133`, write `format(link)` back to
  `sessionStorage` under `STORED` when `#join` runs, preserving the existing
  `removeItem(STORED)` on `#leave`.
- Add Bun unit tests covering reload after Join -> Leave -> Join (invite
  preserved) and reload while away after Leave (invite cleared).

## Closes

- [#304](https://github.com/moq-dev/studio/issues/304)
