# [S] Windows installer

## Goal

Every release ships an unsigned Windows installer of `moq-studio`, built in
CI with the `release` feature and verified to launch and list devices on
Windows.

## Plan

The feature policy is the [epic](/quest/m0/packaging/README.md)'s.

The installer's and executable's icon is an `.ico` that the build generates
from `packaging/live.kixel.studio.svg`, the only drawn copy; never check the
`.ico` in.

No Windows package may enable `cef` before
[Chromium's sandbox for browser sources on Windows](/quest/m1/browser-sandbox.md)
lands: until then a page there renders unsandboxed, which only a build from
source, off by default and warned about in the README, may do.

Decided 2026-11-06 (maintainer, /quest-unblock): Windows ships unsigned
until a release needs SmartScreen reputation.

During Windows verification (after [Pin current moq](/quest/m0/pin-moq.md)
lands), confirm Media Foundation encodes on the render adapter under Settings >
Graphics Power saving (`ea1c225161`) and WASAPI system audio (`4f5880452f`)
works alongside camera, display, window, and microphone listing.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in Media Foundation export-adapter selection (`ea1c225161`) and WASAPI loopback (`4f5880452f`) before shipping the Windows installer
