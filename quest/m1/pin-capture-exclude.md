# [XS] moq-video's capture self-exclusion is pinned

## Goal

The `moq` submodule includes moq-video's display-capture exclusion on macOS so
Studio can exclude its own windows (main window and desktop overlay) from its
own ScreenCaptureKit display capture
([moq-dev/moq#14288](https://github.com/moq-dev/moq/issues/14288)).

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
  `main` ([moq-dev/moq#14288](https://github.com/moq-dev/moq/issues/14288)).
  Check: `moq/rs/moq-video` exposes a display-capture option on macOS that
  excludes the calling app's windows from the `SCContentFilter`.
