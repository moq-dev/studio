# [M] A source that follows the game

## Goal

Add offers a source that shows whichever game or app is in front, rather
than one fixed window. Nothing needs picking again when the game restarts,
opens a new window, or the streamer switches to another. The studio itself is
never followed, and the source only follows apps on an explicit user allowlist
(holding its last picture, or a card the show chooses, while Studio or an
unlisted app is in front) so sensitive apps are never captured by accident.

## Plan

OBS users ask for this by name, and get it from a plugin or another app.

- The foreground app and its window come from moq-video, through
  [its pin](/quest/m1/pin-capture-foreground.md). The source is a new kind
  in moq-scene beside `window`.
- Require an explicit app allowlist (starting with the app picked when adding
  the source, with more apps added in its inspector) rather than following
  every arbitrary desktop window, since per-app private-app markings were
  dropped from [The studio hides its own windows from capture](/quest/m1/privacy-shield.md).
- A switch between apps is a cut inside the source, keeping the layer's
  place and fitting the new window by the layer's fit rule.
- Where the desktop does not report the foreground app, the card says so and
  cannot be added.

Human check: real games, a restart mid-stream, and alt-tabbing fast.

## Required

- [moq-video's foreground app is pinned](/quest/m1/pin-capture-foreground.md) - which app and window are in front
