# [S] Show startup error dialogs, plain-English errors, and accurate vcam states

## Goal

Fatal show-open failures after window creation show a visible `egui` error
screen across all platforms (including Linux/Flatpak), pre-window startup
failures show a native alert on macOS and Windows instead of silently closing
(while Linux pre-window failures continue logging to stderr), no end-user UI
surface leaks Cargo feature flags or Rust crate names, and Virtual Camera
states on Windows, Flatpak, and Linux `v4l2loopback` reflect what the host
actually supports.

Non-goals: implementing Windows virtual camera support (handled in
[Windows virtual camera](/quest/m0/vcam/windows.md)), replacing
`global-hotkey` (handled in
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
implementing Windows CEF sandboxing (handled in
[Chromium's sandbox for browser sources on Windows](/quest/m1/browser-sandbox.md)),
or adding Linux `ashpd/notification` / `zenity` fallback / `GetConsoleProcessList`
/ `STUDIO_NO_DIALOG` plumbing and Wayland GlobalShortcuts retry buttons
(dropped as over-hardening).

## Plan

Why this matters (verified in code):

- **Silent GUI startup crashes (`rs/moq-studio/src/main.rs:212-235, 515-571, 876`)**:
  When `moq-studio` fails before a show opens — either before the window opens
  (e.g., `"cannot open the GPU"`, invalid config) or while opening a show
  (`main.rs:566-571`, storing `self.failed` and closing the window) — it prints
  to stderr and exits. Users launching from Finder, Dock, Flatpak, or Start
  Menu see nothing.
- **Cargo-feature & crate jargon exposed to binary-package users**:
  - `rs/moq-scene/src/browser/mod.rs:64`, `source.rs:1378`, `browser/import.rs:132`:
    `"(enable the \`cef\` feature)"`
  - `rs/moq-studio/src/devices.rs:132`: `"rebuild with \`--features capture\`"`
  - `rs/moq-scene/src/source.rs:1223, 1368`: `"the \`pipewire\` feature"` /
    `"enable the \`capture\` feature"`
  - `rs/moq-studio/src/mix.rs:244, 267`, `ui/shell.rs:1368`, `ui/sound.rs:231`,
    `ui/mixer.rs:717`: `"Needs a build with the \`capture\` feature"`
  - `rs/moq-studio/src/vcam.rs:320`: `"this build has no \`pipewire\` feature"`
  - `rs/moq-studio/src/ui/add.rs:1885`: detects non-retryable errors by string
    matching `!err.contains("--features")`.
  - `rs/moq-scene/src/browser/sandbox.rs:53`: points users to `"as the README
    describes for browser sources on Linux"` instead of naming the per-app
    AppArmor profile fix.
- **Broken platform Virtual Camera states**:
  - **Windows (`rs/moq-studio/src/ui/settings.rs:1720-1755`, `rs/moq-studio/src/vcam.rs:353`)**:
    The toggle looks enabled, fails on click with `"the virtual camera is not
    available on this platform yet"`, and stays stuck ON displaying the error.
  - **Flatpak (`rs/moq-studio/src/vcam.rs:305-330`)**: When PipeWire fails
    inside Flatpak (`/.flatpak-info` present), `vcam::open` falls through to
    `v4l2loopback` and tells Flatpak users to load a kernel module for
    `/dev/video*`.
  - **Linux non-Flatpak `v4l2loopback` (`rs/moq-studio/src/vcam/v4l2.rs:63`)**:
    Omits `exclusive_caps=1`, which browsers require to detect the virtual
    camera.

Implementation steps:

1. **Show fatal startup errors visibly (`rs/moq-studio/src/main.rs`)**:
   - **Post-window show-open failure (`main.rs:566-571`)**: keep the open
     `egui` window on a minimal error screen showing the error message,
     **Copy error**, and **Quit** (works across Linux/Flatpak, macOS, and
     Windows with zero external binaries).
   - **Pre-window fatal failure** (no `egui` window available): on macOS and
     Windows, show `rfd::MessageDialog` (already a direct dependency) when
     interactive GUI launch fails (suppressing dialogs whenever `--headless`,
     `--control`, `ctl`, or `std::io::stderr().is_terminal()` is active, noting
     Windows release builds use `windows_subsystem = "windows"` per
     [windows-manifest-paths-and-shell-open.md](/quest/m0/cross-platform/windows-manifest-paths-and-shell-open.md)).
   - Always log the full error chain to stderr as before.
2. **Replace Cargo-feature/crate jargon with plain-English copy and typed availability (`rs/moq-scene`, `rs/moq-studio`)**:
   - Replace user-facing `"--features ..."`, `"(enable the \`...\` feature)"`,
     and crate-name strings across `moq-scene/src/browser/{mod.rs,import.rs}`,
     `source.rs`, `moq-studio/src/{devices.rs,mix.rs,vcam.rs}`, and surviving
     `ui/*` callers with plain English; keep developer Cargo hints in
     `tracing::debug!` only.
   - Replace `ui/add.rs:1885`'s `!err.contains("--features")` string check with
     a structured `Unavailable { message: String, retryable: bool }` (or
     `devices::Error::Unsupported` vs `Failed`).
   - Update `rs/moq-scene/src/browser/sandbox.rs:53` to point Linux users to
     the per-app AppArmor profile for `moq-studio` (never weakening system-wide
     `userns` sysctls).
3. **Fix platform Virtual Camera states (`rs/moq-studio/src/vcam.rs`, `vcam/v4l2.rs`, `ui/settings.rs`)**:
   - Expose `vcam::SUPPORTED: bool` (false on Windows until
     [Windows virtual camera](/quest/m0/vcam/windows.md) lands) and disable
     the Virtual Camera toggle in `ui/settings.rs` when `!vcam::SUPPORTED`.
   - Inside Flatpak (`Path::new("/.flatpak-info").exists()`), do not fall
     through to `v4l2loopback` when PipeWire fails; report the PipeWire error
     directly.
   - On non-Flatpak Linux (`vcam/v4l2.rs:63`), include
     `sudo modprobe v4l2loopback exclusive_caps=1`.
4. **Tests**:
   - Add unit tests verifying user-facing error helpers contain no
     `--features` / crate-feature jargon, typed retryability in `devices` /
     `ui/add.rs`, Flatpak vs non-Flatpak vcam error formatting, and disabled
     Windows vcam toggle.

Validation: `just ci` passes; `rg` across user-facing UI/error strings finds no
Cargo-feature instructions; post-window show-open failures display the `egui`
error screen on all platforms and macOS/Windows pre-window GUI failures display
a native dialog without blocking headless/CLI runs.

## Related

- [Windows virtual camera](/quest/m0/vcam/windows.md) - turns `vcam::SUPPORTED` on for Windows once implemented
- [Embed Windows DPI manifest, GUI subsystem, and ShellExecuteW folder open](/quest/m0/cross-platform/windows-manifest-paths-and-shell-open.md) - sets `windows_subsystem = "windows"` on Windows release builds
- [Make Quick Start honest across platforms and recoverable on failed sources](/quest/m0/onboarding/quick-start-and-platform-honesty.md) - uses the typed retryability from `devices`
