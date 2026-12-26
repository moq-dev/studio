# [M] Harden macOS Metal surface lifecycle, fullscreen chrome, permissions, and bundle signing

## Goal

On macOS, Studio recovers cleanly from Metal/wgpu swapchain invalidation across
display sleep, clamshell wake, and Retina scale-factor changes; aligns its
custom title bar cleanly in native macOS fullscreen and respects macOS title-bar
double-click preferences; avoids ambushing fresh installs with unsolicited
first-launch Screen Recording TCC prompts while giving clear System Settings
deep-links and Quit & Reopen guidance when permissions are denied; and hardens
`packaging/macos/` (`Info.plist`, `sign.sh`, `notarize.sh`) against Local
Network refusals on macOS 15+, nested framework Mach-O omissions, and transient
notary-log fetch failures.

Non-goals: macOS CoreMediaIO FFI safety or camera extension concurrency (owned
by [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md)),
macOS virtual camera color attachments or empty-queue pacing (owned by
[Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md)),
Carbon hotkey replacement (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
or upstream `moq-video` ScreenCaptureKit / VideoToolbox changes (tracked
upstream in `moq-dev/moq` per `AGENTS.md`).

## Plan

Why this matters (verified in code):

- **Unsolicited first-launch macOS Screen Recording TCC prompt and missing denial recovery (`rs/moq-studio/src/devices.rs:72-86`, `rs/moq-studio/src/ui/start.rs:69`, `rs/moq-studio/src/ui/add.rs:1866`)**:
  On first launch with an empty scene, Quick Start (`ui/start.rs:69`) calls
  `self.devices.list(&self.runtime)` automatically. `devices::find()` calls
  both `moq_video::capture::displays().await` and `windows().await`, each of
  which calls `SCShareableContent::getShareableContentWithCompletionHandler`
  without checking `CGPreflightScreenCaptureAccess()`. On a clean macOS
  install, that triggers macOS's Screen Recording TCC prompt immediately on
  first launch (before the user clicks Screen) and logs raw `NSError` denial
  strings twice. Even worse, macOS TCC only activates a newly granted Screen
  Recording toggle after **Quit & Reopen**, yet neither Quick Start nor Add
  tells the user to relaunch or offers a one-click button to open System
  Settings (`Privacy_ScreenCapture`, `Privacy_Camera`, `Privacy_Microphone`).
- **Metal/wgpu surface lifecycle across display sleep, clamshell wake, and Retina scale changes (`rs/moq-studio/src/engine.rs:101-116`, `rs/moq-studio/src/main.rs:730-805`, `rs/moq-studio/Cargo.toml:57`)**:
  `Gpu::egui()` (`engine.rs:101-116`) passes `WgpuConfiguration::default()`
  without customizing `on_surface_error` or handling swapchain loss/recreation
  after display sleep/wake, clamshell transitions, or external display hotplug,
  and `rs/moq-studio/Cargo.toml:57` does not enable `eframe`'s
  `macos-window-resize-jitter-fix` (or verify surface reconfiguration on
  `WindowEvent::ScaleFactorChanged` when moving Studio between a 2× Retina
  MacBook panel and a 1× external display).
- **macOS native fullscreen title-bar offset and double-click mismatch (`rs/moq-studio/src/ui/shell.rs:352-360`)**:
  `if mac && self.framed { inner.min.x += TRAFFIC_LIGHTS; }` reserves 64 pt
  for traffic lights even when `viewport.fullscreen == Some(true)` (where
  macOS hides traffic lights until the top menu bar slides down), leaving an
  unexplained 64 pt left gap in fullscreen. Double-clicking the title bar
  (`shell.rs:352-355`) always toggles `ViewportCommand::Maximized` instead of
  respecting macOS's `NSUserDefaults` `AppleActionOnDoubleClick` (`Minimize`
  vs `Maximize` / `None`).
- **macOS packaging & notarization gaps (`packaging/macos/Info.plist`, `packaging/macos/sign.sh:91-95`, `packaging/macos/notarize.sh:25`)**:
  - `packaging/macos/Info.plist` omits `NSLocalNetworkUsageDescription`. On
    macOS 15 Sequoia+, connecting to LAN MoQ relays (`https://192.168.x.x`,
    `*.local`) or local guest phones triggers Local Network privacy controls;
    without a usage description, macOS can refuse local-network connections
    without a clear explanation.
  - `packaging/macos/sign.sh:91-95` signs only `"$framework"/Libraries/*.dylib`
    inside `Contents/Frameworks/*.framework` before sealing the framework. Any
    nested Mach-O helper binary or dylib added under `Versions/*/` or
    subdirectories in a future CEF bump would fail notarization with an
    unsigned nested binary error.
  - `packaging/macos/notarize.sh:25` runs `xcrun notarytool log ...` under
    `set -euo pipefail` *before* checking `status == Accepted`; a transient
    Apple notary-log fetch error fails the release job even after Apple
    accepted the notarization.

Implementation steps:

1. **Harden Metal/wgpu surface recovery and Retina resize behavior (`rs/moq-studio/Cargo.toml`, `rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/main.rs`)**:
   - Configure `WgpuConfiguration::on_surface_error` in `Gpu::egui()`
     (`engine.rs:101`) so `SurfaceError::Lost | Outdated` triggers surface
     reconfiguration (`SurfaceErrorAction::RecreateSurface`) with structured
     warning logs instead of crashing or leaving a frozen canvas after macOS
     display sleep, clamshell wake, or external monitor disconnect/reconnect.
   - Forward/request repaint cleanly on `WindowEvent::ScaleFactorChanged` and
     `Events::resumed` in `rs/moq-studio/src/main.rs:730-805` so Retina <->
     1× display drags and display wake immediately re-tessellate crisp UI and
     re-sync `pointer.rs:89`'s `native_pixels_per_point`.
   - Coordinate enabling `eframe`'s macOS resize jitter fix with
     [Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md).
2. **Fix macOS fullscreen title-bar geometry and double-click action (`rs/moq-studio/src/ui/shell.rs`)**:
   - Check `ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false))` at
     `shell.rs:357-360` and omit the `TRAFFIC_LIGHTS` left inset while in
     native macOS fullscreen.
   - Read macOS `AppleActionOnDoubleClick` (via `NSUserDefaults` / `objc2-foundation`)
     for title-bar double-click (`shell.rs:352`): dispatch `Minimized(true)`
     for `"Minimize"`, `Maximized(!maximized)` for `"Maximize"`, and no-op for
     `"None"`.
3. **Avoid unsolicited first-launch TCC prompts and add macOS System Settings recovery (`rs/moq-studio/src/devices.rs`, `rs/moq-studio/src/ui/add.rs`, `rs/moq-studio/src/ui/start.rs`)**:
   - Gate background `SCShareableContent` enumeration in `devices::find()` per
     the maintainer decision under `## Waiting` below using
     `CGPreflightScreenCaptureAccess()` (via `objc2-core-graphics`), so opening
     Studio on a fresh Mac never triggers an unprompted Screen Recording popup.
   - When Screen Recording, Camera, or Microphone access is denied on macOS,
     offer a compact **Open System Settings** button inside the existing Add /
     Quick Start unavailable card that invokes
     `open x-apple.systempreferences:com.apple.preference.security?Privacy_<ScreenCapture|Camera|Microphone>`,
     and explicitly note for Screen Recording that macOS requires quitting and
     reopening Studio after enabling the toggle.
4. **Harden `packaging/macos/` (`packaging/macos/Info.plist`, `packaging/macos/sign.sh`, `packaging/macos/notarize.sh`)**:
   - Add `NSLocalNetworkUsageDescription` to `packaging/macos/Info.plist`
     explaining LAN relay and local guest connections.
   - Update `packaging/macos/sign.sh:91-95` to sign every nested Mach-O
     library/binary inside `Contents/Frameworks/*.framework` depth-first
     (including `Libraries/*.dylib` and any nested `Helpers`/`Versions` Mach-O
     files) before signing the framework bundle itself, keeping
     `codesign --verify --strict --deep` green.
   - Update `packaging/macos/notarize.sh:25` so `status == Accepted` is
     evaluated deterministically and a transient `notarytool log` fetch error
     warns instead of aborting an already-accepted notarization (while still
     fetching and printing the log on `Invalid` / `Rejected`).
5. **Tests & CI**:
   - Add unit tests for macOS double-click action mapping, fullscreen traffic
     light inset calculation, and TCC privacy-pane URL formatting; verify
     `shellcheck`/`shfmt` on `packaging/macos/*.sh` and run `macos.yml` /
     `macos-check.yml` on macOS CI.

No new persistent default window chrome is added; permission recovery buttons
appear only inside existing error cards in Add / Quick Start.

Validation: `just ci` on Linux and macOS CI (`macos-check.yml`, `macos.yml`)
pass; manual verification on Apple Silicon macOS confirms display sleep/wake
and Retina<->1× monitor drag stay crisp and live, fullscreen title bar has no
64 pt dead gap, first launch triggers zero unsolicited TCC dialogs, and
notarization/stapling pass Gatekeeper (`spctl --assess`).

## Hosts

- macos - compiles and verifies `CGPreflightScreenCaptureAccess`, `NSUserDefaults`, Metal surface recovery, and `packaging/macos/` signing/notarization

## Waiting

- Maintainer: On macOS when `CGPreflightScreenCaptureAccess()` is false during
  background device listing (`devices::list()`), should Studio skip calling
  `SCShareableContent` until the user clicks Screen/Window?
  - Skip `SCShareableContent` while ungranted and show an actionable "Allow Screen Recording" card (which triggers the OS prompt on click, plus **Open System Settings** and a Quit & Reopen note if denied) (Recommended) - avoids ambushing every new macOS user with a system permission popup on first launch before they ask to share their screen
  - Keep eager `SCShareableContent` enumeration on launch, and only add the **Open System Settings** + Quit & Reopen guidance on failure - populates display/window names immediately once granted, at the cost of triggering macOS's Screen Recording prompt immediately on first launch

## Related

- [Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md) - updates `eframe` features in `rs/moq-studio/Cargo.toml`
- [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md) - fixes macOS CMIO FFI and extension safety
- [Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md) - fixes macOS CMIO color tags and pacing
- [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465) - introduces typed `devices` retryability and plain-English error helpers in `devices.rs`, `ui/add.rs`, and `ui/start.rs`
