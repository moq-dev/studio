# [S] The studio hides its own windows from capture

## Goal

The studio's own windows never appear in a display capture, its own or
another app's, on macOS and Windows. Per-app capture exclusion and
notification filtering are out of scope.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ hide Studio's own windows
only via OS capture-exclusion flags (rejected: per-app exclusion list and
`pin-capture-exclude.md`, which is macOS-only and adds upstream capture
complexity; dropping capture exclusion completely, which Desktop Overlay Frame
also relies on).

- **The studio's own windows** ask the operating system to leave them out of
  capture where it offers that: `NSWindowSharingNone` (window sharing type) on
  macOS and `WDA_EXCLUDEFROMCAPTURE` (display affinity) on Windows. This needs
  no moq change. Apply it to every native window the studio opens.
- On desktops that do not offer window exclusion (X11 and Wayland), do nothing
  and never claim protection that the OS cannot provide.

Human check: a second capture tool on macOS and Windows, to confirm Studio's
window does not appear in a display capture.
