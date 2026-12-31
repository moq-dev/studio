# [S] End-to-end headless live show integration test

## Goal

Prove the complete headless `m0` production loop in one real `render-sw`
integration test in `rs/moq-studio`: start a headless `moq-studio` instance
against a local `moq-relay`, drive scene, layer, and audio edits over its
authenticated HTTP/WebSocket control API, connect a simulated room guest
(verifying mix-minus return exclusion and program audibility), go live
simultaneously to MoQ + a local `moq-rtmp` ingest listener + local fMP4
recording, and verify every output receives clean decoded video and audio.

Non-goals: real-browser Playwright testing (covered in `m1` by
[browser-smoke-deploy-gate](/quest/m1/browser-smoke-deploy-gate.md) and
[browser-moq-preview-smoke](/quest/m1/browser-moq-preview-smoke.md)), or
blocking on upstream media-quality work (`video-rotation`, `pin-hdr-tonemapping`).

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the 24-hour PR
audit):

- **Promote `m0` E2E test into its own ready quest:** ✅ extract the full
  headless-show end-to-end test out of unsized [m0/README.md](/quest/m0/README.md)
  into a ready `m0` quest while keeping `quest/m0/media-quality/` in `m0` so
  the E2E verification ships immediately without waiting on upstream
  `moq-dev/moq#13160` / `#14157` (rejected: moving `media-quality/` to `m1`;
  keeping the E2E test stranded on `m0/README.md` behind upstream waits).

Implementation steps:

1. **Reuse existing test infrastructure (`rs/moq-studio/src/api/test/`)**:
   - Build on the existing helpers in `rs/moq-studio/src/api/test/room.rs`
     (`GuestRelay`, tone publisher, FFT `check_mix`, `video`) and
     `rs/moq-studio/src/api/test/outputs.rs` (`rtmp`, `ingest`, `recording`)
     rather than duplicating relay, RTMP, or decoder plumbing.
2. **Add one end-to-end headless live show test (`rs/moq-studio/src/api/test/`)**:
   - Start headless `moq-studio` on Lavapipe connected to a local `GuestRelay`
     with a room configured, local `moq-rtmp` destination listener, and local
     fMP4 recording directory.
   - Drive the show strictly through the authenticated HTTP + WebSocket control
     API: create scenes, add/edit sources and layers, take a scene to program,
     mint a guest invite, join a simulated guest publishing distinct video and
     audio tones, place and hear the guest, and verify mix-minus return audio
     excludes the guest's own tone while including another program audio source.
   - Go live (`POST /api/v1/live/start` or WS `go_live` with `{ "on": true }`) and start recording
     simultaneously; verify clean decoded H.264 video and Opus/AAC audio arrive
     on (a) the MoQ relay program broadcast, (b) the local `moq-rtmp` ingest
     listener, and (c) the finalized local fMP4 recording after stopping live
     and shutting down cleanly.
3. **Wire into the software-render gate (`justfile`)**:
   - Include the new `#[ignore]` software-Vulkan test in `justfile`'s
     `render_sw_studio` filter so `sh/check-ignored-tests.sh` and
     `just render-sw` run it automatically in the Linux merge queue.

Validation: `just ci` and `just render-sw` pass cleanly, including three
consecutive runs of the new E2E test without flakes.

## Related

- [api-contract-and-doc-checks](/quest/m0/api-contract-and-doc-checks.md) - verifies the Rust-TS control API contract exercised by this E2E test
- [audio-encode-thread-and-cleanup](/quest/m0/audio-encode-thread-and-cleanup.md) - moves audio encoding off Tokio I/O workers for reliable room/program mixing under load
