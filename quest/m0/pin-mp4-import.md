# [S] Regular MP4 playback via moq-mux

## Goal

The `moq` submodule includes moq-mux's import of a regular, non-fragmented
MP4 ([f1cb6a15d0](https://github.com/moq-dev/moq/commit/f1cb6a15d0)),
and Studio opens, drops, and plays regular `.mp4` media sources directly
without asking the user to remux them with `ffmpeg`.

## Plan

Once [Pin current moq](/quest/m0/pin-moq.md) lands, wire regular MP4 playback
in Studio:

- Update `container()` in `rs/moq-scene/src/media.rs:78-102` to accept regular
  non-fragmented MP4 files via `moq-mux`'s regular MP4 importer instead of
  returning the `ffmpeg -movflags frag_keyframe+empty_moov` error, and verify
  shared media probing (Add > File and drag-and-drop) accepts them.
- Add a test opening and decoding a regular non-fragmented `.mp4` media source
  in Studio, and update `README.md` (`Media files` and `Dropping and pasting`)
  to remove the fragmented-MP4 remux caveat.

Decided 2026-12-10 (maintainer, /quest-plan): ✅ promoted from m3 to m0 so
regular MP4 files play without a manual `ffmpeg` remux, and retired m3
(rejected: leaving in m3; moving to m1; dropping regular MP4 support).

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in moq-mux's regular MP4 importer
