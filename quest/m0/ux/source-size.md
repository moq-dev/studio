# [S] A new layer takes its picture's own shape

## Goal

A layer added from Add, by a click or a drag, takes its source's own aspect
ratio instead of the canvas's: an image file, a video, a camera, and a
picked screen or window. Where the size is not known until the first frame,
the layer adopts it when that frame arrives, once, before anyone resizes it.
A picked window shows the window, with no black band around it.

## Plan

Found trying Add on 2026-11-27 (maintainer, [Try Add](/quest/m1/try-add.md)):
a screenshot added as a layer came out 16:9, and a picked window's layer
showed mostly black.

- Keep the existing file import path for image and video dimensions. Place
  device and show cards using their listed or live dimensions when available.
- When a source reports its size late, fit the untouched layer once. The
  pending fit is session-only. Reopening a saved show before the first
  frame keeps the saved rectangle until it is resized manually.
- A layer dragged onto an occupied slot stays selected at its destination,
  so the inspector and Delete act on it (maintainer, 2026-12-06).
- When a source that was already starting at Add draws its first picture,
  recheck coverage for untouched click additions under it and move a covered
  one in front as an inset. An idle Replay still leaves room for new
  pictures (maintainer, 2026-12-06).

## Waiting

- moq-dev/moq: [Fix padded GNOME window captures](https://github.com/moq-dev/moq/issues/10621)
  with a capture-side regression test. Pin the fix in Studio and repeat
  the GNOME portal test to verify that the fitted layer shows the whole
  window without padding.

## Hosts

- linux - the picked-window black needs a real Wayland desktop and its portal
