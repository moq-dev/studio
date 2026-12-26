# [S] Enable Windows WASAPI and Linux PipeWire system audio in Studio

## Goal

Windows (WASAPI process loopback) and Linux (PipeWire monitor capture) offer
**System audio** (`Source::SystemAudio`) in Studio's device listing, Add >
Audio, and command palette alongside macOS, with clear availability checks and
errors when the audio backend cannot capture desktop sound (such as Linux
builds without `pipewire` or hosts without a PipeWire session).

Non-goals: moving audio sources into the Layers column or auto-adding default
Computer sound layers to new shows (owned by
[Audio is layers](/quest/m0/ux/audio-layers.md)), or adding per-application
audio capture UI (separate follow-up once `Source::AppAudio` schema is
scoped).

## Plan

Why this matters (verified in code):

- `rs/moq-studio/src/devices.rs:91-98` hardcodes `Source::SystemAudio` behind
  `if cfg!(target_os = "macos")`, hiding system audio completely on Windows
  and Linux even after [Pin current moq](/quest/m0/pin-moq.md) brings in
  upstream Windows WASAPI process-loopback (`4f5880452f`) and Linux PipeWire
  system audio (`4533b4c168`).
- `moq-scene`'s `Source::SystemAudio` (`rs/moq-scene/src/source.rs`) already
  forwards directly to `moq_audio::capture::Source::System` on all platforms,
  so Studio only needs `devices.rs` (plus availability detection and error
  polish) to unlock cross-platform desktop audio immediately rather than
  waiting for the `[L]` [Audio is layers](/quest/m0/ux/audio-layers.md)
  overhaul.

Implementation steps:

1. **Expose `Source::SystemAudio` on Windows and Linux (`rs/moq-studio/src/devices.rs`)**:
   - Replace `if cfg!(target_os = "macos")` at `devices.rs:91` with a
     `system_audio_supported()` helper:
     - `macos`: `true` (ScreenCaptureKit, requires `capture`).
     - `windows`: `true` (WASAPI process loopback, requires `capture`).
     - `linux`: `cfg!(feature = "pipewire")` AND PipeWire is reachable (e.g.,
       detected via PipeWire audio host presence or `PIPEWIRE_RUNTIME_DIR` /
       `$XDG_RUNTIME_DIR/pipewire-0` so PulseAudio-only/ALSA-only systems do
       not advertise a source guaranteed to fail).
   - Ensure `Source::SystemAudio` is still offered even if no physical
     microphone is attached (when `audio` is `Ok(vec![])`), and verify it
     never feeds Studio's own monitoring playback back into capture (WASAPI
     excludes Studio's process tree; PipeWire / SCK exclude own output).
2. **Clear error & fallback copy (`rs/moq-studio/src/devices.rs`, `rs/moq-scene/src/source.rs`)**:
   - Ensure opening a scene file containing `Source::SystemAudio` on a Linux
     host without PipeWire (or a build without `pipewire`) produces a
     plain-English error explaining that desktop audio on Linux requires
     PipeWire, without leaking Cargo feature flags.
3. **Tests & docs**:
   - Add unit tests in `rs/moq-studio/src/devices.rs` covering platform gating
     of `Source::SystemAudio` across macOS, Windows, Linux+PipeWire, and Linux
     without PipeWire.
   - Update `README.md` (or `doc/studio.md` if split) so system audio no longer
     reads as macOS-only.

No new persistent window chrome is added; System audio appears inside the
existing Add > Audio picker and command palette.

Validation: `just ci` passes; manual check on Windows (WASAPI loopback) and
Linux PipeWire confirms desktop audio appears in Add > Audio, meters live
audio, excludes Studio's own audio playback, and records cleanly.

## Hosts

- windows - verifies WASAPI process-loopback system audio in Studio
- linux - verifies PipeWire system audio availability detection and capture in Studio

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in Windows WASAPI process loopback (`4f5880452f`) and Linux PipeWire system audio (`4533b4c168`)

## Related

- [Audio is layers](/quest/m0/ux/audio-layers.md) - later adds a default Computer sound layer to new shows on platforms where system audio works
- [Windows installer](/quest/m0/packaging/windows.md) - verifies WASAPI system audio during Windows release validation
