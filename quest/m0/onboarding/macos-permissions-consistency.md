# [S] Keep macOS blocked-device state consistent across Quick Start, Add, and palette

## Goal

Keep macOS blocked-device state consistent across Quick Start, Add, and the
command palette: refresh stale device listings even when window focus returns
while Quick Start is hidden, omit blocked devices from the command palette, and
name the launching app instead of `kixel.live Studio` in source-build System
Settings recovery text.

Non-goals: treating `AVAuthorizationStatus::Restricted` as blocked or keeping
System Audio visible when microphone enumeration fails (owned by
[Fix hotkey FFI UB, shell-open execution risks, and platform boundary bugs](/quest/m0/resilience/platform-hotkeys-open-and-boundary-safety.md)),
or editing the deleted `quest/m0/onboarding/quick-start-and-platform-honesty.md`
cited as item 4 of `#493` (already removed on `main` by `#547`, `904f44a2`).

## Plan

Verified gaps on `main` (items 1–3 of `#493`):

- **Divergent privacy mapping and unfiltered palette**:
  `rs/moq-studio/src/ui/add.rs` (`:574-598, 752-776, 2064-2070`),
  `rs/moq-studio/src/ui/start.rs` (`:52-59, 148-170, 204-210`), and
  `rs/moq-studio/src/ui/palette.rs` (`:240-265`) each map or ignore
  `Listing::blocked` independently. `palette_rows` ignores `Listing::blocked`
  altogether, so it still offers refused cameras, refused microphones, and
  `Source::SystemAudio` even when Add and Quick Start block them (displays and
  windows are already absent when Screen Recording is blocked because
  `devices::screens` returns `Err` and `palette_rows` skips failed lists).
- **Missed refocus refresh when Quick Start is hidden**:
  `Panels::quick_start` (`rs/moq-studio/src/ui/start.rs:79-89`) returns early
  when `!empty(layer)`, bypassing `self.devices.refocus(ui.ctx(), &self.runtime)`
  (`rs/moq-studio/src/ui.rs:2359-2371`). Clicking the Camera card adds a layer
  and hides Quick Start before the user answers macOS's prompt, so returning
  focus never refreshes the listing; undoing the layer shows the refused camera
  as ready instead of offering **Open System Settings**.
- **Packaged-only recovery copy**:
  `Privacy::remedy` (`rs/moq-studio/src/devices.rs:38-58`) hardcodes
  `kixel.live Studio`, whereas macOS attributes permissions for source builds
  to the launching app (such as Terminal), as `README.md:126-129` notes.

Implementation steps:

1. **Share one privacy mapping and filter blocked palette rows (`rs/moq-studio/src/devices.rs`, `rs/moq-studio/src/ui/add.rs`, `rs/moq-studio/src/ui/palette.rs`, `rs/moq-studio/src/ui/start.rs`)**:
   - Extract one shared `Pick::privacy()` method (and/or a free function
     `devices::privacy(source: &Source) -> Option<Privacy>` in
     `rs/moq-studio/src/devices.rs`, keeping `moq-scene` free of macOS
     permission types) mapping `Source::Camera` -> `Privacy::Camera`,
     `Display | Window | PickedDisplay | PickedWindow | SystemAudio` ->
     `Privacy::Screen`, and `Source::Microphone` -> `Privacy::Microphone`, and
     use it across `add.rs`, `palette.rs`, and `start.rs`.
   - Filter blocked picks out of `palette_rows` (including refused cameras,
     refused microphones, and `Source::SystemAudio` when `Privacy::Screen` is
     blocked) while keeping `"Add a source"` so users still reach the recovery
     card.
2. **Refresh stale listings regardless of which surface was open (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/start.rs`)**:
   - Run `Devices::refocus` at top-level frame focus handling regardless of
     whether Quick Start or Add is currently visible, and/or check
     `self.devices.stale(&devices::blocked())` whenever Quick Start reappears,
     so refusal-then-undo and Camera/Microphone System Settings approval
     refresh the listing without restarting the app (Screen Recording still
     requires quitting and reopening Studio per `Privacy::remedy` and
     `README.md:36-38`).
3. **Handle packaged `.app` vs terminal/source launch recovery copy (`rs/moq-studio/src/devices.rs`)**:
   - Do not rely on `NSBundle::mainBundle().bundleIdentifier()` alone, since
     launching `"/Applications/kixel.live Studio.app/Contents/MacOS/moq-studio"`
     from a terminal (`README.md:38-39`) still carries the bundle identifier
     while macOS attributes permissions to Terminal. Detect launch context
     (non-bundle binary or terminal-launched process) or word the recovery text
     to cover both when launched from a terminal/source build (e.g., naming the
     launching app such as Terminal, matching `README.md:126-129`, while
     preserving `"quit and reopen"` for Screen Recording).
4. **Tests and macOS verification**:
   - Add unit tests and CPU `ui_tests` covering blocked palette filtering
     (camera, microphone, system audio, and `"Add a source"` retention), Quick
     Start refocus after layer undo and permission changes, and packaged vs
     terminal/source remedy copy.
   - Manually verify on macOS: Camera and Microphone denial, System Settings
     approval without restart, Screen Recording approval with quit-and-reopen,
     and source-build / `.app` binary launches from Terminal.

Validation: `just ci` passes; macOS manual verification confirms the full
permission-state matrix across Quick Start, Add, and the command palette.

## Hosts

- macos - verify permission prompts, Quick Start refocus, and System Settings recovery text on macOS

## Closes

- [#493](https://github.com/moq-dev/studio/issues/493)

## Related

- [Fix hotkey FFI UB, shell-open execution risks, and platform boundary bugs](/quest/m0/resilience/platform-hotkeys-open-and-boundary-safety.md) - also edits `rs/moq-studio/src/devices.rs` for `Restricted` status and System Audio visibility
- [Flip macOS app bundle, Camera Extension, and signing identifiers to dev.moq.studio](/quest/m0/packaging/rebrand-macos-bundle-id.md) - updates the packaged macOS bundle identifier and app name
