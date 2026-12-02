# [S] Record and decode a show in Flatpak and macOS smoke tests

## Goal

Both `packaging/flatpak/smoke.sh` and `packaging/macos/smoke.sh` keep their
existing empty-show launch and `listed devices` verification, then add the
`rs/moq-scene/src/test_data/clip.mkv` fixture via Studio's `--control` socket,
start and stop a recording, and decode the resulting MP4 with FFmpeg to verify
non-black changing video and the 440 Hz audio tone. Adding hardware-device
tests or changing release cadence is a non-goal.

## Plan

Decided 2026-12-01 (maintainer, /quest-import):
- ✅ Extend the existing Flatpak and macOS smoke scripts to exercise packaged
  recording and decode the output MP4.

Changes:
- Reuse the repo's existing A/V fixture (`rs/moq-scene/src/test_data/clip.mkv`,
  64x64 10 fps `testsrc2` H.264 + 440 Hz stereo Opus) and `--control <socket>`
  / `moq-studio ctl` in `packaging/flatpak/smoke.sh` and
  `packaging/macos/smoke.sh` so no extra build or hardware devices are needed.
- Keep launching on the empty show first so the quick-start path triggers
  device enumeration and the existing `listed devices` check continues to pass.
  Because `clip.mkv` lasts one second and plays once by default
  (`rs/moq-scene/src/file.rs:53-58`), start recording and confirm it is active
  before adding the MKV layer through `ctl` (or enable looping on the source)
  so a slow runner does not record only a still frame and silence.
- In `packaging/flatpak/smoke.sh`, stage the clip inside the sandbox-accessible
  data directory (`~/.var/app/live.kixel.studio/data`) and invoke `ctl` via
  `flatpak run --command=moq-studio` so the Flatpak sandbox can read both the
  fixture and control socket.
- In `.github/workflows/macos.yml`, include
  `rs/moq-scene/src/test_data/clip.mkv` in the signing smoke job's sparse
  checkout (which currently checks out only `packaging/macos`).
- Ensure `ffmpeg` is available on the Flatpak and macOS smoke jobs
  (`.github/workflows/flatpak.yml`, `.github/workflows/macos.yml`) and assert
  that the recorded MP4 decodes cleanly with non-black changing frames and a
  non-silent 440 Hz tone.
- Measure added runtime so it stays well within the ~20-minute release-check
  budget tracked in
  [moq-dev/studio#292](https://github.com/moq-dev/studio/pull/292).

## Closes

- [#310](https://github.com/moq-dev/studio/issues/310)
