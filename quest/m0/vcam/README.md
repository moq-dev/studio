# Virtual camera

## Goal

The studio exposes the program as a system camera, so video-call and
conferencing apps, which offer no ingest API, can use it. The studio has one
toggle for the program, and each OS backend lands on its own.

## Plan

Decided 2026-10-22:
- **Linux:** a PipeWire video sink, which PipeWire-aware apps see as a
  camera. v4l2loopback is only a fallback, because it is a kernel module that
  needs root.
- **Windows:** `MFCreateVirtualCamera` on Windows 11. The legacy DirectShow
  filter that Windows 10 needs is out of scope, because Windows 10 support
  ended in October 2025.
- **macOS:** a CoreMediaIO Camera Extension, which needs signing.
- **Order:** the first backend to land adds the studio toggle.

The Linux backend landed the toggles in Settings > Destinations (originally
one for the program and one per published scene; per-scene virtual cameras are
removed by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)).
Each OS backend is a `vcam::backend` in `rs/moq-studio`, fed tightly packed
RGBA frames of the program on a `vcam` thread only while an app reads the
camera.

The macOS backend is a CoreMediaIO Camera Extension the app bundle carries
(`rs/moq-studio-camera`). It exposes the program's camera ("kixel.live Studio")
and takes pictures on its sink stream only from the signed app (extra
per-scene cameras are removed by
[Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)).
