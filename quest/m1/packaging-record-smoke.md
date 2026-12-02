# [S] Record and decode a show in Flatpak and macOS smoke tests

## Goal

Both `packaging/flatpak/smoke.sh` and `packaging/macos/smoke.sh` open a show
backed by `test_data/clip.mkv`, start and stop a recording via Studio's
`--control` socket, and decode the resulting MP4 with FFmpeg to verify
non-black changing video and the 440 Hz audio tone. Adding hardware-device
tests or changing release cadence is a non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Extend the existing Flatpak and macOS smoke scripts to exercise packaged
  recording and decode the output MP4.

Changes:
- Reuse the repo's existing A/V fixture (`test_data/clip.mkv`, 64x64 10 fps
  `testsrc2` H.264 + 440 Hz stereo Opus) and `--control <socket>` /
  `moq-studio ctl` in `packaging/flatpak/smoke.sh` and
  `packaging/macos/smoke.sh` so no extra build or hardware devices are needed.
- Ensure `ffmpeg` is available on the Flatpak and macOS smoke jobs
  (`.github/workflows/flatpak.yml`, `.github/workflows/macos.yml`) and assert
  that the recorded MP4 decodes cleanly with non-black changing frames and a
  non-silent 440 Hz tone.
- Measure added runtime so it stays well within the ~20-minute release-check
  budget tracked in
  [moq-dev/studio#292](https://github.com/moq-dev/studio/pull/292).

## Closes

- [#310](https://github.com/moq-dev/studio/issues/310)
