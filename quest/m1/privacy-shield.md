# [S] The studio hides its own windows from capture

## Goal

The studio's own windows (the main window and desktop overlay) do not appear in
Studio's own display capture on macOS and Windows, and opt out of third-party
capture paths the OS protects (`WDA_EXCLUDEFROMCAPTURE` on Windows;
`NSWindowSharingNone` on macOS for legacy capture paths, noting that
third-party ScreenCaptureKit apps on macOS ignore `NSWindowSharingNone`).
Per-app capture exclusion for other apps and notification filtering are out of
scope.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ hide Studio's own windows
only (rejected: a user-managed per-app private-apps list; dropping Studio
self-exclusion completely, which Desktop Overlay Frame also relies on).

- **Studio's own macOS display capture:** ScreenCaptureKit ignores
  `NSWindowSharingNone` and `moq-video`'s `open_display` currently passes an
  empty exclusion list to `SCContentFilter::initWithDisplay_excludingWindows`
  (`moq/rs/moq-video/src/capture/screencapture.rs:55-57`). Pass Studio's own
  windows (main window and desktop overlay) to `moq-video`'s exclusion list
  once [moq-video's capture self-exclusion is pinned](/quest/m1/pin-capture-exclude.md).
- **OS window flags:** set `WDA_EXCLUDEFROMCAPTURE` (display affinity) on
  Windows, which excludes Studio's windows from both Studio's own and
  third-party captures, and `NSWindowSharingNone` on macOS for legacy
  third-party capture paths. Apply to every native window Studio opens.
- On desktops that do not offer window exclusion (X11 and Wayland), do nothing
  and never claim protection that the OS cannot provide.

Human check: capture the display with Studio itself and with a second capture
tool on macOS and Windows to confirm Studio's window does not appear in
Studio's display capture (or in third-party Windows capture).

## Required

- [moq-video's capture self-exclusion is pinned](/quest/m1/pin-capture-exclude.md) - excludes Studio's own windows from its macOS ScreenCaptureKit display capture
