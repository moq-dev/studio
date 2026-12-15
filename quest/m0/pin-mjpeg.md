# [XS] moq's MJPEG camera fix is pinned

## Goal

The `moq` submodule includes moq-video's fix for MJPEG-only cameras, and a
Sony ZV-E10 (UVC, MJPEG 1280x720 only) shows a correct picture in the studio
instead of a squashed top half over a blue-tinted bottom half.

## Plan

Found 2026-11-25 trying the first launch on the maintainer's Fedora desktop,
camera added through PipeWire. Decoding is moq-video's
`I420::from_mjpeg`, so the fix lands in moq first. It landed 2026-11-26 as
[moq-dev/moq#9667](https://github.com/moq-dev/moq/pull/9667), and the studio's
pin carries it since it caught up to moq's main. Add the camera on that
desktop and check the picture.

## Hosts

- linux - the camera is on the maintainer's Fedora desktop

## Waiting

- Maintainer (PC): check the Sony ZV-E10 picture on the Fedora desktop (this host has no camera)
  1. Plug in the ZV-E10 (UVC, MJPEG 1280x720 only), switch it to its USB streaming mode, and run `git submodule update --init moq` on the studio checkout at `main` (its `moq` gitlink is `09b14ca4cc36`, which contains moq-dev/moq#9667).
  2. Run `cargo run --release -p moq-studio --features capture,openh264,pipewire`, open a scene, click **Camera**, and pick the ZV-E10 in the camera portal.
  3. Check that the layer shows the whole frame with natural colors, with no squashed top half and no blue-tinted bottom half, and that it keeps moving for a minute.
  4. Reply "done" if it does, which deletes this quest; otherwise reply with a screenshot of the layer and `PIPEWIRE_DEBUG=3` output, since the fix then needs more work in moq first.
