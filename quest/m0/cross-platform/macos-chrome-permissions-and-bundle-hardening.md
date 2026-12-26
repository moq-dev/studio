# [S] Fix macOS fullscreen chrome, first-launch TCC prompt, and notarization packaging

## Goal

On macOS, Studio removes the 64 pt title-bar gap in native fullscreen, avoids
ambushing fresh installs with unsolicited first-launch Screen Recording TCC
prompts while offering **Open System Settings** and Quit & Reopen guidance on
permission denial, declares `NSLocalNetworkUsageDescription` for macOS 15+ LAN
relays/guests, and avoids failing `notarize.sh` after Apple has already
accepted a notarization.

Non-goals: macOS CoreMediaIO FFI safety or camera extension concurrency (owned
by [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md)),
macOS virtual camera color attachments or empty-queue pacing (owned by
[Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md)),
Carbon hotkey replacement (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
reading `NSUserDefaults` `AppleActionOnDoubleClick` or rewriting `sign.sh` for
hypothetical future CEF bundle layouts (dropped as over-hardening), or upstream
`moq-video` ScreenCaptureKit / VideoToolbox changes (tracked in `moq-dev/moq`
per `AGENTS.md`).

## Plan

Decided 2026-12-26 (trimmed and settled from `#473`):

- ✅ Skip `SCShareableContent` during background `devices::list()` while
  `CGPreflightScreenCaptureAccess()` is false, and show an actionable "Allow
  Screen Recording" card (triggering the OS prompt on click, plus **Open System
  Settings** and a Quit & Reopen note if denied) (rejected: eager
  `SCShareableContent` enumeration on launch, which ambushes every fresh macOS
  install with a system permission dialog before the user asks to share their
  screen).

Why this matters (verified in code):

- **Unsolicited first-launch macOS Screen Recording TCC prompt (`rs/moq-studio/src/devices.rs:72-86`, `rs/moq-studio/src/ui/start.rs:69`)**:
  Quick Start calls `devices::list()` automatically on launch, which invokes
  both `moq_video::capture::displays().await` and `windows().await`
  (`SCShareableContent`) without checking `CGPreflightScreenCaptureAccess()`.
  On a fresh macOS install, that triggers macOS's Screen Recording TCC dialog
  immediately on launch, and macOS only activates a newly granted toggle after
  Quit & Reopen — yet Studio never tells the user to relaunch or offers a
  button to open System Settings.
- **macOS native fullscreen title-bar gap (`rs/moq-studio/src/ui/shell.rs:357-360`)**:
  `if mac && self.framed { inner.min.x += TRAFFIC_LIGHTS; }` reserves 64 pt
  for traffic lights even when `viewport.fullscreen == Some(true)` (where
  macOS hides traffic lights), leaving a 64 pt dead gap on the left.
- **macOS packaging gaps (`packaging/macos/Info.plist`, `packaging/macos/notarize.sh:25`)**:
  - `packaging/macos/Info.plist` omits `NSLocalNetworkUsageDescription`, which
    macOS 15 Sequoia+ requires for connecting to LAN MoQ relays or local guest
    phones.
  - `packaging/macos/notarize.sh:25` runs `xcrun notarytool log ...` under
    `set -euo pipefail` before checking `status == Accepted`, so a transient
    notary-log fetch error fails the release job even after Apple accepted the
    submission.

Implementation steps:

1. **Fix macOS fullscreen title-bar geometry (`rs/moq-studio/src/ui/shell.rs`)**:
   - Check `ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false))` at
     `shell.rs:357-360` and omit the `TRAFFIC_LIGHTS` left inset while in
     native macOS fullscreen.
2. **Gate `SCShareableContent` on `CGPreflightScreenCaptureAccess()` and add System Settings recovery (`rs/moq-studio/src/devices.rs`, `rs/moq-studio/src/ui/add.rs`, `rs/moq-studio/src/ui/start.rs`)**:
   - On macOS, check `CGPreflightScreenCaptureAccess()` (via
     `objc2-core-graphics`) before calling `displays()`/`windows()` in
     background `devices::find()`. When false, return a typed ungranted state
     so Quick Start and Add show an actionable "Allow Screen Recording" card
     that requests access on user click.
   - When Screen Recording, Camera, or Microphone access is denied on macOS,
     show a compact **Open System Settings** button inside the existing Add /
     Quick Start unavailable card invoking
     `open x-apple.systempreferences:com.apple.preference.security?Privacy_<ScreenCapture|Camera|Microphone>`,
     noting for Screen Recording that macOS requires quitting and reopening
     Studio after enabling the toggle.
3. **Fix `Info.plist` and `notarize.sh` (`packaging/macos/Info.plist`, `packaging/macos/notarize.sh`)**:
   - Add `NSLocalNetworkUsageDescription` to `packaging/macos/Info.plist`
     explaining LAN relay and local guest connections.
   - Update `packaging/macos/notarize.sh:25` so `status == Accepted` is
     evaluated before fetching the optional log (warning rather than aborting
     if `notarytool log` fails transiently on an accepted submission, while
     still printing the log on `Invalid`/`Rejected`).
4. **Tests & CI**:
   - Add unit tests for fullscreen traffic-light inset calculation and TCC
     privacy-pane URL formatting; run `shellcheck`/`shfmt` on
     `packaging/macos/notarize.sh` and dispatch `macos.yml` per
     `CONTRIBUTING.md`.

No new persistent default window chrome is added; permission recovery buttons
appear only inside existing unavailable cards in Add / Quick Start.

Validation: `just ci` on Linux and macOS CI (`macos-check.yml`, `macos.yml`)
pass; manual check on Apple Silicon macOS confirms no 64 pt fullscreen gap and
zero unsolicited TCC prompts on fresh launch.

## Hosts

- macos - compiles and verifies `CGPreflightScreenCaptureAccess` and `packaging/macos/` notarization

## Related

- [Trim wgpu to per-platform native backends](/quest/m0/deps/trim-wgpu-backends.md) - updates `eframe` features in `rs/moq-studio/Cargo.toml`
- [Fix macOS virtual camera FFI safety and camera extension concurrency](/quest/m0/resilience/macos-vcam-ffi-and-extension-safety.md) - fixes macOS CMIO FFI and extension safety
- [Tag virtual camera color metadata, fix sent/dropped accounting, and remove macOS CMIO sleep judder](/quest/m0/media-quality/vcam-color-metadata-and-pacing.md) - fixes macOS CMIO color tags and pacing
- [Show startup error dialogs, plain-English errors, and accurate vcam states](/quest/m0/onboarding/actionable-errors-and-startup-dialog.md) - introduces typed `devices` retryability in `devices.rs`
