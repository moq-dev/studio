# [M] Replace global-hotkey with direct Win32 and macOS Carbon calls

## Goal

Windows and macOS global hotkeys register directly through Win32
`RegisterHotKey` (via existing `windows-sys 0.61`) and macOS Carbon
`RegisterEventHotKey`, deleting `global-hotkey 0.9` along with the 3rd
`windows-sys` version (`0.59.0`), `crossbeam-channel`, `keyboard-types`, and
the process-global `ROUTE` static.

## Plan

Decided 2026-12-25 (maintainer, /quest-plan): ✅ replace `global-hotkey 0.9`
with direct Win32 `RegisterHotKey`/`WM_HOTKEY` and macOS Carbon
`RegisterEventHotKey` (rejected: keeping `global-hotkey 0.9` until upstream
bumps `windows-sys`). Studio already hand-wrote X11 (`hotkeys/x11.rs`),
Wayland portal (`hotkeys/portal.rs`), Windows layout polling on
`windows-sys 0.61` (`hotkeys/layout.rs`), and a 140-line `KeyCode -> Code`
adapter plus global `static ROUTE` workaround in `hotkeys/native.rs`.

- **Windows (`rs/moq-studio/src/hotkeys/windows.rs`):**
  - Replace the Windows path of `hotkeys/native.rs` with a message-only window
    (`HWND_MESSAGE`) on a dedicated thread calling `RegisterHotKey` /
    `UnregisterHotKey` via `windows-sys 0.61` (using existing
    `Win32_UI_Input_KeyboardAndMouse` and `Win32_UI_WindowsAndMessaging`
    features) directly on Win32 virtual keys from `hotkeys/layout.rs` (dropping
    the `KeyCode -> global_hotkey::Code -> VK` round-trip).
  - Keep `NumpadEnter` refusal, `Foreground` layout-change re-registration,
    `ERROR_HOTKEY_ALREADY_REGISTERED` -> `"another app holds this key"`, and
    clean window destruction + thread join on `Drop`.
- **macOS (`rs/moq-studio/src/hotkeys/macos.rs`):**
  - Replace the macOS path of `hotkeys/native.rs` with Carbon
    `RegisterEventHotKey` / `UnregisterEventHotKey` and `InstallEventHandler`
    (`#[link(name = "Carbon", kind = "framework")]`) using physical macOS
    keycodes (`winit::platform::scancode::PhysicalKeyExtScancode` / `kVK_*`
    table) and per-instance handler `user_data` (no process-global `ROUTE`
    static), unregistering and removing the event handler on `Drop`.
- Delete `rs/moq-studio/src/hotkeys/native.rs` and remove `global-hotkey = "0.9"`
  from `rs/moq-studio/Cargo.toml:162`.
- Verify `cargo tree --locked --target x86_64-pc-windows-msvc -p moq-studio --features release -i windows-sys@0.59.0`
  and `-i crossbeam-channel` print nothing, run `just ci`, and dispatch
  `nightly.yml` on the PR branch (calling `macos-check.yml` and
  `windows-build.yml`, which are `workflow_call`-only) so both platform
  implementations compile and pass tests.

## Hosts

- macos - compiles and tests Carbon global hotkey FFI
- windows - compiles and tests Win32 `RegisterHotKey` FFI

## Required

- [Close feature-matrix, Windows CI, and ignored-test filter blind spots](/quest/m0/dev-quality/ci-feature-and-windows-checks.md) - makes `windows-build.yml` run `just check-rust && just test-rust` instead of only `cargo build` so `nightly.yml` verifies Windows hotkey tests
