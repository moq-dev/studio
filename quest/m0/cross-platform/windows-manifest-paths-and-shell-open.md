# [S] Embed Windows DPI manifest, GUI subsystem, and ShellExecuteW folder open

## Goal

`moq-studio.exe` on Windows embeds a Win32 application manifest
(`PerMonitorV2` DPI awareness, `longPathAware`, `UTF-8` active code page, and
Windows 10/11 compatibility), launches without spawning a black console window
from Explorer or the Start Menu (attaching to a parent terminal when invoked
from CLI), and opens folders via Win32 `ShellExecuteW` instead of `explorer`.

Non-goals: building the Windows installer or embedding the `.ico` resource
(owned by [Windows installer](/quest/m0/packaging/windows.md)), Windows
virtual camera support (owned by [Windows virtual camera](/quest/m0/vcam/windows.md)),
sandboxing Windows browser sources (owned by
[Chromium's sandbox for browser sources on Windows](/quest/m1/browser-sandbox.md)), replacing
`global-hotkey` (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
or speculative DOS reserved-name (`CON`/`LPT9`), `\\?\` path-equality, and
Credential Manager blob-size special-casing (dropped as over-hardening).

## Plan

Decided 2026-12-26 (trimmed and settled from `#473`):

- ✅ Build release `moq-studio.exe` with
  `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` and call
  `AttachConsole(ATTACH_PARENT_PROCESS)` when invoked from a terminal — zero
  console flash on Explorer/Start Menu launches and CEF subprocesses with a
  single executable, trading off interactive `cmd`/PowerShell shells returning
  immediately instead of waiting for a GUI-subsystem process to exit
  (rejected: keeping the console subsystem with `FreeConsole()`, which flashes
  a console window on every Start Menu launch; shipping a second
  `moq-studio-cli.exe` launcher binary).

Why this matters (verified in code):

- **No Windows manifest and DXGI runs before winit DPI init (`rs/moq-studio/src/main.rs:219, 867`, `rs/moq-studio/build.rs`)**:
  `main()` initializes `engine::Gpu::new(engine::Gpu::BACKENDS)` (D3D12/DXGI)
  at `main.rs:219` before `EventLoop::with_user_event().build()` at
  `main.rs:867`, and `build.rs` embeds no Windows application manifest.
  Initializing DXGI prior to DPI-awareness registration risks freezing process
  DPI awareness before `winit` sets `PerMonitorV2` (causing blurry swapchains
  and shifted `GetCursorPos`/`ScreenToClient` drag coordinates in
  `rs/moq-studio/src/pointer.rs:58-68`). Without `<longPathAware>true</longPathAware>`
  and `<activeCodePage>UTF-8</activeCodePage>`, deep or non-ASCII user paths
  break under Win32 APIs. Without `windows_subsystem = "windows"`, launching
  from Explorer or the Start Menu spawns a persistent console window whose
  close button terminates the live broadcast.
- **Broken `explorer` folder open (`rs/moq-studio/src/shelf.rs:139`, called from `rs/moq-studio/src/ui/settings.rs:1022`)**:
  `Command::new("explorer").arg(path)` silently opens `Documents` instead of
  the target folder on Windows when given a `\\?\` verbatim path, forward
  slashes, or commas.

Implementation steps:

1. **Embed Windows application manifest and GUI subsystem (`rs/moq-studio/build.rs`, `rs/moq-studio/src/main.rs`)**:
   - Embed a Windows side-by-side application manifest resource via `build.rs`
     (coordinating cleanly with any `.rc` / icon resource added by
     [Windows installer](/quest/m0/packaging/windows.md)) declaring:
     - `dpiAware = true/pm` and `dpiAwareness = PerMonitorV2`
     - `longPathAware = true`
     - `activeCodePage = UTF-8`
     - Windows 10/11 `supportedOS` GUID (`{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}`).
   - Add `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`
     in `rs/moq-studio/src/main.rs`, and at the start of `main()` on Windows
     call `AttachConsole(ATTACH_PARENT_PROCESS)` (ignoring failure when no
     parent console exists) so CLI runs (`--help`, `--headless`, `ctl`) still
     write output to their invoking terminal while Explorer/Start Menu launches
     and CEF subprocesses show zero console window.
2. **Replace `explorer` with `ShellExecuteW` (`rs/moq-studio/src/shelf.rs`, `rs/moq-studio/Cargo.toml`)**:
   - Place the OS folder-open helper in a small standalone location outside
     `shelf.rs` (so it survives
     [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md))
     and use Win32 `ShellExecuteW` (`"open"`, UTF-16 null-terminated path with
     normal backslashes and `\\?\` stripped when `< MAX_PATH`), adding the
     `Win32_UI_Shell` and `Win32_System_Console` features on `windows-sys`.
3. **Tests**:
   - Add cross-platform unit tests for Windows path preparation passed to
     `ShellExecuteW` (stripping `\\?\` for short paths, normalizing slashes)
     and verify `just check-rust` / `just test-rust` on Windows CI.

No new persistent UI chrome is added.

Validation: `just ci` on Linux and `windows-build.yml` on Windows pass; manual
verification on Windows confirms no console window on GUI launch, crisp
`PerMonitorV2` rendering across mixed-DPI monitors, and `ShellExecuteW` opening
folders reliably.

## Hosts

- windows - compiles and tests the Win32 manifest, GUI subsystem, and `ShellExecuteW` open helper

## Related

- [Windows installer](/quest/m0/packaging/windows.md) - adds the `.ico` resource and Windows release packaging/smoke test
- [Chromium's sandbox for browser sources on Windows](/quest/m1/browser-sandbox.md) - moves CEF's subprocesses, `moq-studio.exe` until then, to an executable that also needs `PerMonitorV2` and GUI-subsystem handling
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes `shelf.rs`, so the `ShellExecuteW` folder-open helper lives outside `shelf.rs`
