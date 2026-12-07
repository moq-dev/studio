# [M] Studio on Windows

## Goal

`moq-studio` is run, not only compiled, on Windows, and whatever only shows
up there is fixed: camera, display, window, and microphone sources, plus the
window, preview, program, and publish path. Only Linux was built and run when
the studio landed.

## Plan

- System audio is `Unsupported` there until
  [Windows capture parity](https://github.com/moq-dev/moq/blob/main/quest/m3/capture-windows.md)
  adds WASAPI loopback, so that quest runs it.
- Build with `--features capture`, since a default build has no camera,
  display, window, microphone, or system-audio sources.
- Hotkeys, from [moq-dev/studio#84](https://github.com/moq-dev/studio/pull/84),
  only compiled for Windows so far: run the keypad keys, the refusal of
  keypad Enter (Windows' hotkey API cannot tell it from Enter), and a
  keyboard layout switch while a game has focus, which re-registers every
  binding on its physical key.
- The window effects' read of Windows' animation setting
  (`rs/moq-studio/src/fx/motion.rs`, from
  [moq-dev/studio#85](https://github.com/moq-dev/studio/pull/85)) has not run
  there either.

The `windows-latest` Windows build suite (`.github/workflows/windows-build.yml`),
which Nightly and the release checks call, compiles
`moq-studio --features release` for Windows; this quest runs it.

Found 2026-12-01 setting up the `windows` host (moq-dev/studio#293, which
also made Windows open wgpu on Direct3D12 so Media Foundation encodes the
program at all):

- Add's camera list fails at random with `CoInitializeEx: Cannot change
  thread mode after it is set`: moq-audio's cpal enters COM single-threaded on
  a tokio blocking-pool thread and leaves it there, and moq-video's Media
  Foundation listing, later landing on the same thread, asks for
  multi-threaded. The fix lands in moq-dev/moq first; this quest checks it
  after the bump.
- Media Foundation binds the first hardware encoder it enumerates, whatever
  adapter the program renders on, so with Settings > Graphics set to Power
  saving for the studio the program fails with `set D3D manager: The
  parameter is incorrect`. Hybrid laptops, whose iGPU drives the display,
  likely hit the same. moq's
  [Media Foundation encodes on the texture's adapter](https://github.com/moq-dev/moq/blob/main/quest/m3/mf-encode-adapter.md)
  owns it; check the program there after the bump.
- `--watch` once stopped with `unsupported audio configuration: a write of
  960 frames ... overflows this channel, with room for 480` while the studio
  it played encoded on Intel QSV; find out whether it reproduces.
- The first network use raises a Windows Firewall prompt for `moq-studio`.
  A relay dialed out to works without allowing it.

## Hosts

- windows - it runs the studio on real Windows hardware

## Related

- [Hardware validation](https://github.com/moq-dev/moq/blob/main/quest/m5/video-hardware.md) - capture paths not yet run on real machines
