# [S] Show startup error dialogs, plain-English errors, and actionable platform recovery

## Goal

Fatal GUI startup failures show a visible error window, native dialog, or
desktop notification instead of silently closing, no end-user UI surface leaks
Cargo feature flags or Rust crate names, and platform-specific traps in Virtual
Camera (Windows, Flatpak, Linux `v4l2loopback`, macOS approval) and Wayland
GlobalShortcuts give accurate disabled states or one-click recovery actions.

Non-goals: implementing Windows virtual camera support (handled in
[Windows virtual camera](/quest/m0/vcam/windows.md)), replacing
`global-hotkey` (handled in
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
or implementing Windows CEF sandboxing (handled in
[Chromium's sandbox for browser sources on Windows](/quest/m1/browser-sandbox.md)).

## Plan

Why this matters (verified in code):

- **Silent GUI startup crashes (`rs/moq-studio/src/main.rs:212-235, 515-571, 876`, `rs/moq-studio/src/engine.rs:95`)**:
  When `moq-studio` fails before a show opens — either before the window opens
  (e.g., `"cannot open the GPU"`, invalid config, or window creation error) or
  while the window is opening a show (`main.rs:566-571`, storing `self.failed`
  and closing the window) — it prints to stderr and exits. Users launching
  from Finder, Dock, Flatpak desktop menu, or Windows Start Menu see nothing
  (on Windows, the binary has no `windows_subsystem`, so a Start Menu console
  flashes closed immediately). Note also that under `xdg-portal`, `rfd 0.18`'s
  `MessageDialog` shells out to `zenity`, which is absent inside the Linux
  Flatpak sandbox, whereas `ashpd` is already a direct Linux dependency
  (`rs/moq-studio/Cargo.toml:133`).
- **Cargo-feature & crate jargon exposed to binary-package users**:
  - `rs/moq-scene/src/browser/mod.rs:64`, `source.rs:1378`, `browser/import.rs:132`:
    `"(enable the \`cef\` feature)"`
  - `rs/moq-studio/src/devices.rs:132`: `"rebuild with \`--features capture\`"`
  - `rs/moq-scene/src/source.rs:1223, 1368`: `"the \`pipewire\` feature"` /
    `"enable the \`capture\` feature"`
  - `rs/moq-studio/src/mix.rs:244, 267`, `ui/shell.rs:1368`, `ui/sound.rs:231`,
    `ui/mixer.rs:717`, `ui/graph.rs:668`: `"Needs a build with the \`capture\`
    feature"`
  - `rs/moq-studio/src/vcam.rs:320`: `"this build has no \`pipewire\` feature"`
  - `rs/moq-studio/src/ui/add.rs:1885`: detects non-retryable errors by string
    matching `!err.contains("--features")`!
  - `rs/moq-scene/src/browser/sandbox.rs:53`: points users to `"as the README
    describes for browser sources on Linux"` instead of giving the concrete
    Ubuntu/AppArmor `userns` fix (and will rot once `README.md` splits into
    `doc/`).
- **Platform Virtual Camera & Wayland Hotkey dead ends**:
  - **Windows Virtual Camera (`rs/moq-studio/src/ui/settings.rs:1720-1755`, `rs/moq-studio/src/vcam.rs:353`)**:
    The toggle looks enabled, fails on click with `"the virtual camera is not
    available on this platform yet"`, and stays stuck ON displaying the error.
  - **Flatpak Virtual Camera (`rs/moq-studio/src/vcam.rs:305-330`)**: When
    PipeWire fails inside the Flatpak sandbox (`/.flatpak-info` present),
    `vcam::open` still falls through to `v4l2loopback` and tells Flatpak users
    to load a kernel module for `/dev/video*` — impossible inside the sandbox.
  - **Linux non-Flatpak `v4l2loopback` (`rs/moq-studio/src/vcam/v4l2.rs:63`)**:
    Tells users to load `v4l2loopback` without mentioning `exclusive_caps=1`,
    which Chromium/browsers require to see the virtual camera.
  - **macOS Virtual Camera approval (`rs/moq-studio/src/vcam/macos.rs:353`)**:
    Tells users to `"turn this camera off and on again"` after allowing the
    extension in System Settings instead of offering a **Try again** button in
    Settings > Virtual camera.
  - **Wayland GlobalShortcuts portal decline (`rs/moq-studio/src/hotkeys/portal.rs:31, 93`, `rs/moq-studio/src/ui/settings.rs:1461`)**:
    If the user dismisses the desktop's GlobalShortcuts prompt once, hotkeys
    stay stuck in `Reach::Focused` for the rest of the session with no **Ask
    desktop again** button to re-trigger the portal request.

Implementation steps:

1. **Show startup errors visibly across every GUI platform (`rs/moq-studio/src/main.rs`, `rs/moq-studio/Cargo.toml`, `packaging/*/smoke.sh`)**:
   - Trigger visible GUI error reporting on **any fatal startup error before a
     show opens**, including both pre-window errors (`Gpu::new`, config/bind,
     window creation) and post-window show-open failures (`main.rs:566-571`,
     where `self.failed` currently closes the window silently):
     - **Post-window fatal failure (`main.rs:566-571`)**: keep the open `egui`
       window on a minimal error view showing the error message, **Copy
       error**, and **Quit** button (zero external binaries; works identically
       inside Flatpak, Wayland, macOS, and Windows).
     - **Pre-window fatal failure** (no `egui` window available):
       - **macOS & Windows**: show `rfd::MessageDialog` (native `NSAlert` /
         Win32 `MessageBoxW`).
       - **Linux (including Flatpak)**: send a desktop notification via the
         existing `ashpd` dependency (`rs/moq-studio/Cargo.toml:133`, adding
         its `"notification"` feature -> `org.freedesktop.portal.Notification`,
         which works inside the Flatpak sandbox with no `zenity` binary),
         falling back to `zenity`/`kdialog` only if the portal fails outside
         Flatpak. Verify the Flatpak failure notification path inside the
         Flatpak smoke environment (`packaging/flatpak/smoke.sh` or an isolated
         check).
     - Always log the full error chain to stderr as before.
   - **When to suppress GUI startup dialogs / blocking error views** (so CLI
     users and CI never hang):
     - Suppress whenever `--headless` is set, `--control` is set, `ctl` is
       invoked, or `STUDIO_NO_DIALOG=1` is set in the environment (intentionally
       not prefixed with `MOQ_` so it never clashes with
       `#[usage(unknown_env(prefix = "MOQ_"))]` in `main.rs:57`) — and export
       `STUDIO_NO_DIALOG=1` in both `packaging/macos/smoke.sh` (`:86, 154`) and
       `packaging/flatpak/smoke.sh` (`:87`) so CI smoke tests still fail fast
       instead of waiting 300 s.
     - On Unix, also suppress when `std::io::stderr().is_terminal()` is true.
     - On Windows (where the binary creates a console on Start Menu launch so
       `stderr().is_terminal()` is still true), suppress only when the process
       shares a parent terminal (`GetConsoleProcessList` returning `> 1`, via
       adding `"Win32_System_Console"` to `windows-sys` in
       `rs/moq-studio/Cargo.toml:192`), and show the dialog when the process
       owns its console (`<= 1`) or has no console.
2. **Replace Cargo-feature/crate jargon with plain-English copy and typed availability (`rs/moq-scene`, `rs/moq-studio`)**:
   - Replace every user-facing `"--features ..."`, `"(enable the \`...\`
     feature)"`, and crate-name message across `moq-scene/src/browser/mod.rs`,
     `browser/import.rs`, `source.rs`, `moq-studio/src/devices.rs`, `mix.rs`,
     `vcam.rs`, `ui/shell.rs`, `ui/sound.rs`, and any still-present audio/hotkey
     callers (`ui/mixer.rs`, `ui/graph.rs`, `hotkeys/native.rs` if not already
     deleted by sibling quests) with plain English (e.g., `"Web pages are not
     included in this build."`, `"Camera and screen capture are not included in
     this build."`, `"Audio monitoring is not included in this build."`, `"This
     key cannot be used as a global shortcut on this system."`). Keep developer
     Cargo hints in `tracing::debug!` logs only.
   - Replace `ui/add.rs:1885`'s `!err.contains("--features")` string check with
     a structured `Unavailable { message: String, retryable: bool }` (or
     `devices::Error::Unsupported` vs `Failed`) so retryability never depends on
     message text.
   - Update `rs/moq-scene/src/browser/sandbox.rs:53` to point Linux users to the
     **per-app AppArmor profile** for `moq-studio` (matching `README.md:1129-1145`
     and CI, linking to the browser-source AppArmor troubleshooting section);
     never suggest weakening system-wide `userns` sysctls.
3. **Fix platform Virtual Camera states and recovery (`rs/moq-studio/src/vcam.rs`, `vcam/v4l2.rs`, `vcam/macos.rs`, `ui/settings.rs`)**:
   - Expose `vcam::SUPPORTED: bool` (false on platforms without a backend yet,
     such as Windows before [Windows virtual camera](/quest/m0/vcam/windows.md)
     lands). In `ui/settings.rs`, disable the Virtual Camera toggle when
     `!vcam::SUPPORTED` and explain `"Virtual camera is not yet available on
     Windows."` instead of letting users flip it ON into a permanent error.
   - On Linux inside Flatpak (`Path::new("/.flatpak-info").exists()`), do not
     fall back to `v4l2loopback` or mention kernel modules when PipeWire fails;
     report the PipeWire error clearly with a hint to check that PipeWire is
     running and accessible.
   - On non-Flatpak Linux (`vcam/v4l2.rs:63`), include
     `sudo modprobe v4l2loopback exclusive_caps=1` in the `v4l2loopback`
     guidance so browsers detect the virtual camera on the first try.
   - In Settings > Virtual camera (`ui/settings.rs:1745`), add a **Try again**
     button whenever `camera.error.is_some()` (which calls `set_camera(scene, false)`
     then `set_camera(scene, true)` or a dedicated `retry_camera`), and update
     `vcam/macos.rs:353` to tell the user to click **Try again** after granting
     System Settings approval.
4. **Add Wayland GlobalShortcuts retry (`rs/moq-studio/src/hotkeys.rs`, `hotkeys/portal.rs`, `ui/settings.rs`)**:
   - Add a `retry()` path on the Wayland portal hotkey backend and surface an
     **Ask desktop again** button in Settings > Hotkeys whenever the portal
     backend is in `Reach::Focused` due to a declined/failed portal request.
5. **Tests**:
   - Add unit tests verifying no user-facing error helper returns `--features`
     or `` `cef` `` / `` `capture` `` / `` `pipewire` ``, testing typed
     retryability in `devices` / `ui/add.rs`, testing Flatpak vs non-Flatpak
     vcam error formatting, and testing Windows disabled toggle + macOS/Wayland
     retry actions in UI tests.

Validation: `just ci` passes; `rg` across user-facing UI/error strings finds no
Cargo-feature instructions; non-interactive GUI startup failures display a
native dialog without blocking headless/CLI runs.

## Related

- [Windows virtual camera](/quest/m0/vcam/windows.md) - turns `vcam::SUPPORTED` on for Windows once implemented
- [Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md) - removes `hotkeys/native.rs` and its `global-hotkey` error string
- [Make Quick Start honest across platforms and recoverable on failed sources](/quest/m0/onboarding/quick-start-and-platform-honesty.md) - uses the typed retryability from `devices`
