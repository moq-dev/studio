# Close cross-platform runtime, permission, and input gaps

## Goal

Fix the verified cross-platform runtime and UX gaps across Windows, macOS, and
Linux: Windows DPI manifest, GUI subsystem, and `ShellExecuteW` folder open;
macOS native fullscreen title-bar alignment, first-launch Screen Recording TCC
avoidance, Local Network plist entry, and `notarize.sh` resilience; Windows
WASAPI and Linux PipeWire system audio enablement; and Linux/Windows
`Super`/`Win` hotkeys, unfocused hotkey repaints, and Wayland clipboard paste.

Non-goals:

- Editing `moq/` in this repository (media, capture, codec, audio, catalog,
  and transport fixes land upstream in `moq-dev/moq` first per `AGENTS.md`
  and arrive via [Pin current moq](/quest/m0/pin-moq.md)).
- Duplicating concurrency, teardown, and macOS CoreMediaIO FFI safety work
  owned by [Harden Studio pipeline safety, teardown, and failure recovery](/quest/m0/resilience/README.md).
- Duplicating virtual camera color metadata, frame accounting, or CMIO
  sub-frame pacing owned by
  [Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md).
- Duplicating onboarding error UX or Flatpak `--recordings` wrapper removal
  owned by [Make first-launch, going live, recording, and troubleshooting self-explanatory](/quest/m0/onboarding/README.md).
- Duplicating the unsigned Windows installer ([Windows installer](/quest/m0/packaging/windows.md)),
  Windows virtual camera ([Windows virtual camera](/quest/m0/vcam/windows.md)),
  Windows CEF bring-up ([Browser sources on Windows](/quest/m0/browser-source/windows.md)),
  direct Win32/Carbon hotkey replacement ([Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
  or single-backend `wgpu` trimming ([Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md)).
- Speculative hybrid-GPU adapter selection, PipeWire daemon-restart backoff
  loops, Flatpak PulseAudio fallbacks, or portal-dialog parenting gymnastics
  (dropped as over-hardening on 2026-12-26).

## Plan

Three of the four child quests are immediately implementable on `main`;
system audio enablement waits on [Pin current moq](/quest/m0/pin-moq.md):

- [Embed Windows DPI manifest, GUI subsystem, and ShellExecuteW folder open](/quest/m0/cross-platform/windows-manifest-paths-and-shell-open.md)
- [Fix macOS fullscreen chrome, first-launch TCC prompt, and notarization packaging](/quest/m0/cross-platform/macos-chrome-permissions-and-bundle-hardening.md)
- [Enable Windows WASAPI and Linux PipeWire system audio in Studio](/quest/m0/cross-platform/enable-windows-linux-system-audio.md)
- [Fix Super/Win hotkey modifier, unfocused hotkey repaints, and Wayland clipboard](/quest/m0/cross-platform/linux-wayland-x11-input-and-hotkeys.md)
