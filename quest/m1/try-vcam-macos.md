# [S] The macOS virtual camera reaches apps on a Mac

## Goal

On a Mac running a signed release, turning a virtual camera on installs the
camera extension after one approval in System Settings, and FaceTime, Zoom,
and Chrome list "kixel.live Studio" and show its picture. Installing the next
release replaces the extension without a reboot. Whatever breaks on the way is
fixed here.

## Plan

Tried 2026-12-26 (maintainer and agent, on an M5 Pro with macOS 27.2.1 and
v0.0.1): one approval installed the extension without a reboot, macOS listed
the camera, and `kcfg` and `krdg` read back. Turning the camera on again then
failed with `no camera 6B1D0F4E-...`: the extension named no legacy device id,
so macOS listed the camera by one it made up. That is fixed, and no picture
has reached an app yet.

moq-dev/studio#217 added the extension without running it: installing a
system extension takes the release's Developer ID profile and a person's
approval, which no runner has. Check first what it assumed:

- The app reaches the extension's custom properties (`kcfg`, `krdg`) through
  `CMIOObjectGetPropertyData` and `CMIOObjectSetPropertyData`, and hears
  `krdg` change through a listener block.
- A camera's sink stream is the one whose `kCMIOStreamPropertyDirection` is 0.
- `consumeSampleBufferFromClient` waits for a picture; when it returns none,
  the extension looks again a frame later.
- The extension's team-prefixed app group needs no provisioning profile of
  its own under a Developer ID signature.
- Apps take 32-bit BGRA.

`log stream --predicate 'subsystem == "com.apple.cmio"'` and
`systemextensionsctl list` show what the system made of it.

## Hosts

- macos - approving the extension needs a Mac's GUI session

## Waiting

- Maintainer (action): on an Apple silicon Mac, install the first release after v0.0.1 to Applications, turn on Settings > Destinations > Virtual camera, allow the extension in System Settings > General > Login Items & Extensions > Camera Extensions if asked, turn the camera off and on again, and pick "kixel.live Studio" in FaceTime or Photo Booth, and report what it showed. Only a person can approve a system extension (System Settings asks for the user's password or Touch ID), and only a release's signature lets it install. `mini` already allows v0.0.1's, so updating there also tests the replacement. Check: `systemextensionsctl list` shows the new version of `live.kixel.studio.camera` as `[activated enabled]`, and the app shows the program.
