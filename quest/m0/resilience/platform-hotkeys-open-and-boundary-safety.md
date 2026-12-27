# [S] Fix hotkey FFI UB, shell-open execution risks, and platform boundary bugs

## Goal

Eliminate the macOS Carbon hotkey `Box<Route>` aliasing UB, worker-thread
Carbon calls, broken keycode mappings, and Windows NULL-`HKL` hotkey drops
introduced in `#494`; split and harden `open::open` so untrusted `.stream.toml`
paths can never execute binaries on Windows or inject flags on Unix (`#487`);
and close the remaining macOS `Restricted` permission (`#485`), Flatpak
`VK_DRIVER_FILES` leak (`#419`), and `--headless` host-clipboard leak (`#452`).

Non-goals: reverting `#494` back to `global-hotkey` or redesigning the Hotkeys
settings UI.

## Plan

Decided 2026-12-27 (maintainer delegated all decisions during `/quest-plan`):
✅ fix the direct Win32/Carbon hotkey FFI in place (keeping `mac_key_code` for
keys winit 0.30.13's `to_scancode()` omits such as `CapsLock`, `PrintScreen`,
`ContextMenu`, `NumpadComma`, `Lang1`/`Lang2`, `IntlRo`, and
`NativeKeyCode::MacOS`) rather than reverting `#494` back to `global-hotkey`
(rejected: reverting `#494` and restoring 4 crates + its process-global
static).

Implementation steps:

1. **Fix macOS Carbon hotkey soundness, thread affinity, and keycodes (`rs/moq-studio/src/hotkeys/macos.rs`)**:
   - Allocate `Route` via `Box::into_raw`, store `*mut Route` on `Native`
     instead of moving `Box<Route>` by value after handing its raw pointer to
     `InstallEventHandler`, access `registered` through the raw pointer while
     installed, and reclaim via `Box::from_raw` in `Drop` strictly *after*
     `RemoveEventHandler`.
   - Enforce main-thread affinity for Carbon HIToolbox calls (`InstallEventHandler`,
     `RegisterEventHotKey`, `UnregisterEventHotKey`, `RemoveEventHandler`,
     `GetApplicationEventTarget`) and stop `carbon_delivers_current_ids_only`
     from calling Carbon APIs on a `cargo test` worker thread.
   - Replace `route.registered.lock().unwrap()` inside `unsafe extern "C" fn deliver`
     with non-panicking poison handling returning `EVENT_NOT_HANDLED_ERR`.
   - Keep `mac_key_code` (winit 0.30.13's `to_scancode()` returns `None` for
     `CapsLock`, `PrintScreen`, `ContextMenu`, `NumpadComma`, `Lang1`,
     `Lang2`, `IntlRo`, and `NativeKeyCode::MacOS`) and fix its mappings:
     correct `KeyCode::PrintScreen` from USB HID `0x46` to `kVK_F13` (`0x69`),
     and restore `KeyCode::ContextMenu` (`0x6e`), `KeyCode::NumpadClear`
     (`0x47`), and `PhysicalKey::Unidentified(NativeKeyCode::MacOS(code))`.
2. **Fix Windows NULL-`HKL` hotkey drops and message-loop teardown (`rs/moq-studio/src/hotkeys/layout.rs`, `rs/moq-studio/src/hotkeys/windows.rs`)**:
   - In `layout::Foreground`, ignore NULL `HKL` (`0`, returned when focus is on
     Console, UWP/Store, UAC, or lock screen) instead of storing `0` and
     unregistering every relabeled letter/digit/punctuation hotkey; keep the
     last non-null `HKL` (or fall back to the thread/system layout).
   - In `windows.rs`, prevent out-of-order queued `Command::Replace` entries if
     `post_message` fails, guard posting against a torn-down/destroyed `HWND`,
     and remove unreachable `WM_QUIT => break`.
3. **Split and harden `open::open` (`rs/moq-studio/src/open.rs`, `rs/moq-studio/src/ui/settings.rs`, `rs/moq-studio/src/ui.rs`)**:
   - Replace overloaded `open::open` with `open_dir(path: &Path)` (for
     Recording settings) and `open_url(url: &str)` (for macOS System Settings
     `x-apple.systempreferences:` panes).
   - In `open_dir`, verify `std::fs::metadata(path)?.is_dir()` (rejecting
     `.bat`/`.exe`/`.lnk`/regular files), pass `"explore"` instead of `"open"`
     to `ShellExecuteW` on Windows, and resolve to an absolute path
     (`std::path::absolute(path)`) on every Unix so the argument always starts
     with `/` and can never be parsed as an option flag (do **not** pass `--`,
     which `xdg-open` rejects as an unexpected option).
   - Decode `ShellExecuteW`'s integer return code (`<= 32`, e.g.
     `ERROR_FILE_NOT_FOUND`, `SE_ERR_ACCESSDENIED`, `SE_ERR_NOASSOC`) instead
     of reading stale `std::io::Error::last_os_error()`.
4. **Close remaining platform boundary gaps**:
   - `rs/moq-studio/src/devices.rs`: treat `AVAuthorizationStatus::Restricted`
     as blocked alongside `Denied` in `devices::blocked()`, and stop hiding
     `System audio` when microphone enumeration fails (`devices.rs:197-205`).
   - `rs/moq-studio/src/control/headless.rs`, `rs/moq-studio/src/ui.rs`,
     `rs/moq-studio/src/ui/drop.rs`: never fall through to host desktop
     `arboard::Clipboard` when running `--headless`.
   - `packaging/flatpak/live.kixel.studio.yml`: add
     `--unset-env=VK_DRIVER_FILES` matching `flake.nix:262,273`.
5. **Validation**:
   - Unit tests for `open_dir` rejecting non-directory files (including
     executable extensions) and resolving `-`-prefixed relative directory
     names to absolute paths without `--`, `ShellExecuteW` error code
     decoding, Windows `Foreground` preserving layout across `HKL == 0`,
     `mac_key_code` covering `CapsLock` (`0x39`), `PrintScreen` (`0x69`),
     `ContextMenu` (`0x6e`), `NumpadClear` (`0x47`), and
     `NativeKeyCode::MacOS`, and `--headless` empty/plain-text paste never
     reading `arboard`.
   - `just ci` on Linux, native `just test-rust` on macOS and Windows, plus
     dispatch `flatpak.yml` on the branch per `CONTRIBUTING.md`.

## Hosts

- linux - `just ci` and Flatpak check
- macos - Carbon FFI and AVAuthorizationStatus tests
- windows - Win32 hotkey and ShellExecuteW tests

## Related

- [#493](https://github.com/moq-dev/studio/issues/493) - related macOS device permission UX follow-up
