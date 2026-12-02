# [S] Studio on Windows

## Goal

What is left of running `moq-studio` on Windows, beyond what
moq-dev/studio#295 ran there, works or is fixed: the hotkeys and the window
effects' animation setting with a person at the keyboard, and Add's camera
listing, the program under Settings > Graphics Power saving, and `--watch`'s
sound once the moq fixes they wait on are bumped.

## Plan

Run 2026-12-01 on the `windows` host (Intel iGPU plus an RTX 5060 Ti, a
Razer Kiyo Pro, one 2560x1440 display) with a `--features capture` debug
build, driven through UI Automation, which egui's accesskit serves there
(`--control` takes a Unix socket, so neither it nor `--headless` runs on
Windows). It worked: the window, the quick start, Add's lists, a camera, a
display, and a window source (Windows.Graphics.Capture), the microphone, the
preview and program, going live to a loopback relay with the program
encoded by Media Foundation on the GPU route, quitting while live, and
`--watch` playing that broadcast with each source over it.

- Add's camera list fails at random with `CoInitializeEx: Cannot change
  thread mode after it is set` (0x80010106), and the first launch shows
  **Camera: Unavailable** in the quick start: opening the default microphone
  leaves a tokio blocking-pool thread in a COM single-threaded apartment
  (cpal's WASAPI host), and Media Foundation's listing, landing on it, asks
  for a multi-threaded one. A `current_thread` runtime reproduces it every
  time with `moq_audio::capture::devices().await` and then
  `moq_video::capture::cameras().await`. The fix lands in moq-dev/moq first;
  after the bump, check the quick start's Camera on the first launch with a
  microphone.
- Media Foundation binds the first hardware encoder it enumerates, whatever
  adapter the program renders on, so Settings > Graphics Power saving for the
  studio fails the program with `set D3D manager: The parameter is
  incorrect`. moq's
  [Media Foundation encodes on the texture's adapter](https://github.com/moq-dev/moq/blob/main/quest/m3/mf-encode-adapter.md)
  owns it; check the program there after the bump.
- `--watch` once stopped with `a write of 960 frames ... overflows this
  channel, with room for 480` while the studio it played encoded on Intel
  QSV. It did not reproduce in four minutes with the program on NVIDIA's
  encoder, which is where Media Foundation encodes it now; the host has no
  speaker connected, so the sound reached the bus but not an output. Retry
  on QSV once the adapter fix lets Power saving pick it.

## Waiting

- Maintainer (PC): on the `windows` host, run `cargo run -p moq-studio --features capture` with NumLock on, and in Settings > Hotkeys bind Mic to Keypad 1 and Scene to Keypad 2, and try binding Panic to keypad Enter. Then give a game (or any full-screen app) focus and press Keypad 1 and Keypad 2. Verify: keypad Enter is refused with a reason, the tab names the keys **Keypad 1** and **Keypad 2**, Keypad 1 mutes Mic, Keypad 2 takes Scene, each fires once, and the focused app does not see either key.
- Maintainer (PC): on the `windows` host, add a second keyboard layout with letters elsewhere (French AZERTY) in Settings > Time & language > Language & region, bind Mic to Ctrl+Q on the US layout, give a game focus, switch to AZERTY with Win+Space, and press the same physical key (printed A on AZERTY) with Ctrl. Verify: Mic mutes, the Hotkeys tab still says Ctrl+Q, and Ctrl plus the key printed Q on AZERTY does nothing. Remove the layout afterward.
- Maintainer (PC): on the `windows` host, with the studio live or recording, turn Settings > Accessibility > Visual effects > Animation effects off, then on again. Verify: while off, the record dot and the tally frame hold still and a cut shows no burst; turned back on, they move again without restarting the studio.
- moq-dev/moq: Media Foundation's camera listing survives a thread that cpal left in a COM single-threaded apartment, then `just upgrade-moq` brings it here. Check the cross-repo follow-up in moq-dev/studio#295 has landed on moq's `main`.
- moq-dev/moq: [Media Foundation encodes on the texture's adapter](https://github.com/moq-dev/moq/blob/main/quest/m3/mf-encode-adapter.md) lands on moq's `main` and is bumped here.

## Hosts

- windows - it runs the studio on real Windows hardware

## Related

- [Hardware validation](https://github.com/moq-dev/moq/blob/main/quest/m5/video-hardware.md) - capture paths not yet run on real machines
