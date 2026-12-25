# [XS] moq-video's capture self-exclusion is pinned

## Goal

The `moq` submodule includes moq-video's display-capture exclusion on macOS so
Studio can exclude its own windows (main window and desktop overlay) from its
own ScreenCaptureKit display capture, from
[exclude windows from macOS display capture](https://github.com/moq-dev/moq/blob/main/quest/0.23/capture-exclude.md).

## Plan

Once the wait clears, advance it with `just upgrade-moq` in its own PR, fixing
whatever the new API breaks here.

Studio only needs to exclude its own windows (not a user-configured list of
third-party private apps), so any narrow API that excludes specified window
IDs or the current process's own windows in `SCContentFilter` satisfies this
pin.

## Waiting

- moq-dev/moq: `moq-video`'s macOS `ScreenCaptureKit` display capture can
  exclude the calling app's windows (whether by app or by window) on moq's
  `main`. Check: `moq/rs/moq-video` exposes a display-capture option on macOS
  that excludes the calling app's windows from the `SCContentFilter`.
