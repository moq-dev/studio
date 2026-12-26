# [M] Harden Windows DPI manifest, GUI subsystem, paths, shell open, and borderless chrome

## Goal

`moq-studio.exe` on Windows embeds a proper Win32 application manifest
(`PerMonitorV2` DPI awareness, `longPathAware`, `UTF-8` active code page, and
Windows 10/11 compatibility), launches as a GUI app without spawning a console
window while preserving CLI output when invoked from a terminal, fixes
borderless maximize/Aero Snap behavior, rejects Windows reserved DOS device
names and fixes case/`\\?\`-verbatim path comparisons, opens folders via
Win32 `ShellExecuteW` instead of `explorer`, and reports Windows Credential
Manager token size limits clearly.

Non-goals: building the Windows installer or embedding the `.ico` resource
(owned by [Windows installer](/quest/m0/packaging/windows.md)), Windows
virtual camera support (owned by [Windows virtual camera](/quest/m0/vcam/windows.md)),
Windows CEF browser sources (owned by
[Browser sources on Windows](/quest/m0/browser-source/windows.md)), replacing
`global-hotkey` (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
or touching `record/repair.rs` / `show.history.toml` (deleted by
[Simplify local recording to single-program fMP4 and drop per-source tracks](/quest/m0/prune/simplify-recording-and-source-tracks.md)
and [Simplify show storage to atomic show.toml and in-memory undo](/quest/m0/prune/simplify-show-storage.md)).

## Plan

Why this matters (verified in code):

- **No Windows manifest and DXGI runs before winit DPI init (`rs/moq-studio/src/main.rs:219, 867`, `rs/moq-studio/build.rs`)**:
  `main()` initializes `engine::Gpu::new(engine::Gpu::BACKENDS)` (D3D12/DXGI)
  at `main.rs:219` *before* `EventLoop::with_user_event().build()` at
  `main.rs:867`, and `build.rs` embeds no Windows application manifest.
  Initializing DXGI prior to DPI-awareness registration risks freezing process
  DPI awareness before `winit` sets `PerMonitorV2` (causing blurry swapchains
  and shifted `GetCursorPos`/`ScreenToClient` drag coordinates in
  `rs/moq-studio/src/pointer.rs:58-68`). Without `<longPathAware>true</longPathAware>`,
  deep `%APPDATA%\moq-studio\shows\...` or `%USERPROFILE%\Videos\...` paths
  hit the 260-char `MAX_PATH` ceiling (`recording_name.rs` targets 255-byte
  filenames alone). Without `<activeCodePage>UTF-8</activeCodePage>`, C/FFI
  dependencies using ANSI Win32 APIs corrupt non-ASCII user profile paths.
  Without `windows_subsystem = "windows"`, every Explorer/Start Menu launch
  and CEF subprocess spawn flashes or holds a `cmd.exe` console window whose
  close button terminates the live broadcast.
- **Borderless maximize covers the taskbar and breaks Aero Snap (`rs/moq-studio/src/main.rs:859`, `rs/moq-studio/src/ui/shell.rs:354, 1772`)**:
  Setting `with_decorations(false)` strips `WS_CAPTION | WS_THICKFRAME` in
  `winit 0.30`. Maximizing via the title bar button (`shell.rs:1772`) or
  double-click (`shell.rs:354`) covers the Windows taskbar and clips past
  monitor bounds, `Win+Arrow` / edge-drag Aero Snap and Windows 11 Snap
  Layouts stop working, and native window drop shadows/rounded corners vanish.
- **Windows reserved DOS device names, case-sensitive path equality, and `\\?\` verbatim prefixes (`rs/moq-studio/src/show.rs:289, 384-396`, `rs/moq-studio/src/ui/shows.rs:155`, `rs/moq-studio/src/ui/drop.rs:342-358`)**:
  - `show::rename` (`show.rs:384-396`) checks only the 9 `RESERVED` characters
    and accepts Windows DOS device names (`CON`, `PRN`, `AUX`, `NUL`,
    `COM1`..`COM9`, `LPT1`..`LPT9`, case-insensitive, including with any
    extension such as `CON.toml`) as well as trailing dots or spaces.
  - `show::in_storage` (`show.rs:289`) compares `std::path::absolute(parent) == std::path::absolute(dir)`
    and `ui/shows.rs:155` compares `Some(&show.path) != open.as_ref()` with
    case-sensitive, verbatim-prefix-sensitive `PathBuf` equality — failing on
    Windows whenever drive-letter casing (`C:\` vs `c:\`) or `\\?\` prefixes
    differ.
  - `ui/drop.rs:342-358` (`beside()`) calls `canonicalize()` on both `dir`
    and `path`, which yields `\\?\C:\...` verbatim paths on Windows and can
    fail `strip_prefix` against mapped drives or leak verbatim prefixes into
    error messages or saved paths.
- **Broken `explorer` folder open (`rs/moq-studio/src/shelf.rs:139`, called from `rs/moq-studio/src/ui/settings.rs:1022`)**:
  `Command::new("explorer").arg(path)` silently opens `Documents` instead of
  the target folder on Windows when given a `\\?\` verbatim path, forward
  slashes, or commas/special characters.
- **Opaque Windows Credential Manager size limit (`rs/moq-studio/src/stream.rs:692-720`)**:
  Windows Credential Manager caps `CredentialBlob` at
  `CRED_MAX_CREDENTIAL_BLOB_SIZE` (2560 bytes, or 1280 UTF-16 code units when
  encoded as UTF-16LE). Multi-scope MoQ JWTs that exceed that ceiling fail
  inside `windows_native_keyring_store` with an opaque OS error instead of
  telling the user the token exceeds Windows Credential Manager's limit and
  how to pass it via `--connect-token` / `MOQ_CONNECT_TOKEN`.

Implementation steps:

1. **Embed Windows application manifest and GUI subsystem handling (`rs/moq-studio/build.rs`, `rs/moq-studio/src/main.rs`)**:
   - Embed a Windows side-by-side application manifest resource via `build.rs`
     (coordinating cleanly with any `.rc` / icon resource added by
     [Windows installer](/quest/m0/packaging/windows.md)) declaring:
     - `dpiAware = true/pm` and `dpiAwareness = PerMonitorV2`
     - `longPathAware = true`
     - `activeCodePage = UTF-8`
     - Windows 10/11 `supportedOS` GUIDs (`{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}`).
   - Enable `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`
     in `rs/moq-studio/src/main.rs` and, on Windows when invoked with CLI flags
     like `--help`/`--version` or non-GUI modes (or whenever a parent console
     is present), call `AttachConsole(ATTACH_PARENT_PROCESS)` so terminal
     output still reaches PowerShell/cmd without popping a console window on
     Start Menu launches or CEF helper spawns.
2. **Fix Windows borderless chrome, maximize bounds, and Aero Snap (`rs/moq-studio/src/main.rs`, `rs/moq-studio/src/ui/shell.rs`)**:
   - Implement the maintainer's chosen Windows window-chrome strategy under
     `## Waiting` below so maximizing respects `MONITORINFO.rcWork` (never
     covering the taskbar), Aero Snap (`Win+Left`/`Right`/`Up`) works, and
     window shadows/rounded corners render properly at 100%–250% DPI scaling.
3. **Harden Windows path validation, comparison, and `ShellExecuteW` open (`rs/moq-studio/src/show.rs`, `rs/moq-studio/src/ui/shows.rs`, `rs/moq-studio/src/ui/drop.rs`, `rs/moq-studio/src/shelf.rs`)**:
   - Extract a shared cross-platform filename/path helper validating against
     Windows reserved DOS device names (`CON`, `PRN`, `AUX`, `NUL`,
     `COM1`..`COM9`, `LPT1`..`LPT9`, plus superscript variants if any,
     case-insensitive before the first `.`) and trailing dots/spaces; enforce
     it in `show::rename` (`show.rs:384`) and dropped/pasted filenames in
     `ui/drop.rs:342-405` (prefixing/sanitizing colliding drop stems safely).
   - Add a `same_path(a, b)` helper (using `same_file::is_same_file` when both
     exist and falling back to case-insensitive, verbatim-stripped normalized
     path comparison on Windows) and use it in `show::in_storage`
     (`show.rs:289`) and `ui/shows.rs:155`. Normalize `\\?\` verbatim prefixes
     cleanly in `ui/drop.rs::beside` without breaking long paths.
   - Replace `Command::new("explorer").arg(path)` in a standalone OS
     folder-open helper (kept independent of `shelf.rs` so it survives
     [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md))
     with Win32 `ShellExecuteW` (`"open"`, UTF-16 null-terminated path with
     normal backslashes and `\\?\` stripped when `< MAX_PATH`), adding the
     needed `Win32_UI_Shell` feature on `windows-sys`.
4. **Classify Windows Credential Manager size failures (`rs/moq-studio/src/stream.rs`)**:
   - In `Credentials::set` (`stream.rs:703`), inspect `keyring_core::Error::TooLong`
     (and Windows blob-size errors) and return an actionable error stating the
     Windows Credential Manager limit and offering `--connect-token` /
     `MOQ_CONNECT_TOKEN` (matching the credential-store guidance style in
     [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465)).
5. **Tests**:
   - Add cross-platform unit tests covering reserved DOS device names
     (`CON`, `con`, `nul.txt`, `COM1`, `LPT9`, trailing dots/spaces), Windows
     path normalization/verbatim stripping, and `Credentials::set` `TooLong`
     formatting; verify `just check-rust` and `just test-rust` on Windows CI.

No new persistent UI chrome is added.

Validation: `just ci` on Linux and `windows-build.yml` on Windows pass; manual
verification on Windows confirms no console flash on GUI launch, crisp
PerMonitorV2 rendering across mixed-DPI monitors, taskbar-respecting maximize
and Aero Snap, and `ShellExecuteW` opening Unicode and `\\?\`-canonicalized
folders reliably.

## Hosts

- windows - compiles and tests the Win32 manifest, `AttachConsole`, `ShellExecuteW`, and `WM_NCCALCSIZE` chrome behavior

## Waiting

- Maintainer: How should Studio render window chrome on Windows to fix
  taskbar-covering maximize and broken Aero Snap?
  - Keep the custom Studio title bar using Win32 `WS_THICKFRAME | WS_MAXIMIZEBOX | WS_MINIMIZEBOX | WS_CAPTION` with a `WM_NCCALCSIZE` + `DwmExtendFrameIntoClientArea` window subclass (Recommended) - preserves the unified single-bar Studio layout while restoring taskbar-aware maximize, `Win+Arrow` Aero Snap, Win11 Snap Layouts, and native shadows/rounded corners
  - Switch Windows to a native dark title bar (`with_decorations(true)` + `DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE)`) and drop `window_buttons`/`edges` on Windows - zero Win32 subclass maintenance, at the cost of ~32 px of extra vertical chrome above the Studio bar

## Related

- [Windows installer](/quest/m0/packaging/windows.md) - adds the `.ico` resource and Windows release packaging/smoke test
- [Browser sources on Windows](/quest/m0/browser-source/windows.md) - spawns `moq-studio.exe` CEF subprocesses that also benefit from `windows_subsystem = "windows"` and `PerMonitorV2`
- [Delete Replay, Clips, Markers, and the REVIEW page](/quest/m0/prune/drop-replay-review-markers.md) - removes `shelf.rs`, so the `ShellExecuteW` folder-open helper must live outside `shelf.rs`
- [Simplify show storage to atomic show.toml and in-memory undo](/quest/m0/prune/simplify-show-storage.md) - simplifies `show.rs` alongside our reserved-name and path-equality fixes
