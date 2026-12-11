# [S] Regular MP4 playback via moq-mux

## Goal

The `moq` submodule includes moq-mux's import of a regular, non-fragmented
MP4, from
[moq-mux imports a regular MP4](https://github.com/moq-dev/moq/blob/main/quest/m3/mp4-import.md),
and Studio opens, drops, and plays regular `.mp4` media sources directly
without asking the user to remux them with `ffmpeg`.

## Plan

Once the wait clears, advance the `moq` submodule with `just upgrade-moq`,
fix any API breaks, and wire regular MP4 playback in Studio:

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

## Waiting

- moq-dev/moq: the upstream quest above lands. Check: that quest's PR has
  merged on moq's `main`, deleting its file, and `ContainerFormat` in
  `rs/moq-mux/src/import/format.rs` offers regular MP4. A quest file that
  moved, or went away without its work landing, does not count.
