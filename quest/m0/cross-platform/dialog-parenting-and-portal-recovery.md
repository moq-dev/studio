# [S] Parent native file dialogs and make Wayland/Flatpak portal revocation recoverable

## Goal

Every native file and folder picker in Studio attaches to the live window as
its parent across Wayland/Flatpak, X11, Windows, and macOS (and includes
case-insensitive uppercase extension filters on Linux), revoking a Wayland
ScreenCast share surfaces a clear one-click **Pick again** action without
relying on deleted `dark.rs` code, a `portal.toml` persistence hiccup never
kills a live Wayland screen share, and Flatpak camera listing avoids ambushing
first-launch users with an unsolicited Camera portal prompt while explaining
how to recover from a cached portal denial.

Non-goals: bypassing Quick Start's camera-listing wait for Wayland's Screen
card (already owned by [Editor leftovers](/quest/m0/ux/editor-leftovers.md)),
modifying `moq-video`'s upstream `portal_negotiate` ScreenCast parenting
(belongs in `moq-dev/moq` per `AGENTS.md`), or removing the Flatpak
`--recordings` desktop wrapper (planned in
[moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465)).

## Plan

Why this matters (verified in code):

- **Unparented `rfd::AsyncFileDialog` pickers and Linux case-sensitive globs (`rs/moq-studio/src/ui/start.rs:283`, `rs/moq-studio/src/ui/settings.rs:1058`, `rs/moq-studio/src/ui/shows.rs:171`)**:
  - All three native pickers construct `rfd::AsyncFileDialog::new()` on a Tokio
    worker without calling `.set_parent(...)`. On Wayland/Flatpak,
    `org.freedesktop.portal.FileChooser` receives an empty `parent_window`,
    causing the picker to open unfocused or behind Studio; on Windows,
    `IFileOpenDialog` opens non-modally and easily slips behind Studio's
    borderless window; on macOS, `NSOpenPanel` floats detached rather than as
    a window sheet.
  - `ui/settings.rs:1063` (`&["jwk", "json"]`) and `ui/shows.rs:171`
    (`&["toml"]`) omit uppercase extensions on Linux, even though
    `ui/start.rs:276` explicitly duplicates extensions in uppercase because
    `xdg-desktop-portal` matches filter globs case-sensitively (hiding
    `.TOML`, `.JWK`, and `.JSON` files on Linux).
- **Portal revocation recovery gap (`rs/moq-studio/src/ui/layers.rs:290-335`, `rs/moq-studio/src/ui/inspector.rs:150-190`, `rs/moq-scene/src/source.rs:1204-1211`)**:
  - When a Wayland/Flatpak user clicks **Stop sharing** in GNOME or KDE's top
    bar, PipeWire terminates the stream, `source.rs` clears the restore token
    and sets `Status::Failed(...)`, and the layer row (`ui/layers.rs:300-318`)
    shows only a small red dot with hover text. The user must select the layer
    and guess that **Reload** (`ui/inspector.rs:179`) re-opens the system
    screen picker (`ui/dark.rs`'s **Pick again** badge only fired on
    `Lost::Dark` and is slated for deletion by
    [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md)).
  - In `rs/moq-scene/src/source.rs:1204-1211`, `Driver::picked` runs
    `tokio::select! { result = self.capture(...), err = picker::keep(&mut watch, claim) => err }`.
    If writing `portal.toml` fails transiently (e.g., read-only
    `$XDG_STATE_HOME`, lock error, disk full), `picker::keep` returns an `Err`
    and `tokio::select!` immediately **aborts the live screen capture** mid-broadcast
    even though the PipeWire node is healthy.
- **Flatpak Camera portal first-launch ambush and sticky denial (`rs/moq-studio/src/devices.rs:54`, `rs/moq-studio/src/ui/start.rs:69`, `rs/moq-studio/src/ui/add.rs:1866`)**:
  Inside Flatpak (`/.flatpak-info` present), Quick Start calls
  `devices::list()` automatically on launch, which calls
  `moq_video::capture::cameras().await` -> `org.freedesktop.portal.Camera::request_access()`.
  That pops a system Camera permission prompt immediately on launch before the
  user clicks Camera. If the user clicks Deny, Flatpak's permission store
  caches `"no"` permanently and never prompts again; Studio displays the raw
  portal error with no explanation that the permission must be re-enabled in
  desktop Privacy/Apps settings (or via `flatpak permission-reset live.kixel.studio`).

Implementation steps:

1. **Parent all `rfd::AsyncFileDialog` calls and fix Linux extension filters (`rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/start.rs`, `rs/moq-studio/src/ui/settings.rs`, `rs/moq-studio/src/ui/shows.rs`)**:
   - Build a small `dialog_parent(frame: &eframe::Frame)` helper passing the
     live `eframe::Frame` (which implements `HasWindowHandle` +
     `HasDisplayHandle`) into `rfd::AsyncFileDialog::new().set_parent(frame)`
     *on the UI thread* before handing the configured `AsyncFileDialog` future
     to `Task::spawn` (avoiding sending raw window handles across threads
     unsafely — `rfd::AsyncFileDialog::set_parent` extracts the platform handle
     / Wayland export upfront when called on the window thread).
   - Extract a shared `filter_extensions(&[&str]) -> Vec<String>` helper that
     duplicates uppercase extensions on Linux (`cfg!(target_os = "linux")`)
     and use it across `ui/start.rs:276`, `ui/settings.rs:1063`, and
     `ui/shows.rs:171`.
2. **Make Wayland ScreenCast revocation clearly recoverable (`rs/moq-studio/src/ui/inspector.rs`, `rs/moq-studio/src/ui/layers.rs`, `rs/moq-scene/src/source.rs`)**:
   - In `rs/moq-scene/src/source.rs:1204-1211`, log `picker::keep` and
     `picker::store` errors via `tracing::warn!` instead of letting a grant
     persistence error abort an active `self.capture(...)` branch or mask a
     clean capture run.
   - In `ui/inspector.rs:150-190` (and the layer context menu in
     `ui/layers.rs` / `ui/build.rs`), when a `Source::PickedDisplay` or
     `Source::PickedWindow` is in `Status::Failed(_)` or `Status::Ended`,
     label its recovery action explicitly **"Pick again"** and wire it to
     `state.pick_again(&name)` (`rs/moq-studio/src/engine.rs:604`,
     `rs/moq-scene/src/source.rs:553`) — *not* `state.restart(&name)`
     (`source.rs:545`), which only drops the feed without forgetting the
     stored grant in `portal.toml` (so failures other than Stop sharing would
     silently reopen the stale grant without showing the picker). Keep
     `State::pick_again` / `Sources::pick_again` intact when
     [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md)
     removes `ui/dark.rs` (currently its only UI caller).
3. **Handle Flatpak Camera portal deferral and sticky-denial guidance (`rs/moq-studio/src/devices.rs`, `rs/moq-studio/src/ui/add.rs`, `rs/moq-studio/src/ui/start.rs`)**:
   - When `Path::new("/.flatpak-info").exists()`, apply the maintainer choice
     under `## Waiting` below for whether background `devices::list()` defers
     the Camera portal request until user intent.
   - When camera listing or capture returns a permission-denied error inside
     Flatpak, wrap the surfaced message with actionable recovery instructions
     (enable Camera for kixel.live Studio in system Settings > Apps/Privacy, or
     run `flatpak permission-reset live.kixel.studio`).
4. **Tests**:
   - Add unit tests covering `filter_extensions` (uppercase inclusion on Linux,
     no duplicates elsewhere), `Driver::picked` continuing to stream when
     `portal.toml` cannot be written, inspector/menu **"Pick again"** label on
     failed portal sources, and Flatpak Camera denial guidance formatting.

No new persistent default window chrome is added; **"Pick again"** replaces
**"Reload"** on failed portal sources inside the existing inspector and layer
context menu.

Validation: `just ci` passes; manual check on Wayland/Flatpak confirms file
dialogs stay modal/parented, `.TOML`/`.JWK` uppercase files appear in pickers,
and clicking **Stop sharing** in GNOME/KDE allows one-click **Pick again**
recovery.

## Hosts

- linux - exercises Wayland/Flatpak portal dialogs, case-sensitive extension filters, and ScreenCast revocation recovery
- macos - verifies `NSOpenPanel` sheet parenting
- windows - verifies `IFileOpenDialog` modal parenting over the borderless window

## Waiting

- Maintainer: Inside a Flatpak sandbox (`/.flatpak-info` present), should
  background `devices::list()` on Quick Start skip calling the Camera portal
  until the user clicks Camera (avoiding an unsolicited permission prompt on
  first launch whose "Deny" Flatpak caches permanently)?
  - Defer the Flatpak Camera portal call until the user clicks Quick Start's Camera card or opens Add > Camera (Recommended) - prevents accidental permanent camera denials from surprise startup popups, while non-sandboxed Linux keeps eager enumeration
  - Keep eager Camera portal enumeration on Flatpak launch and only add the sticky-denial recovery hint (`Settings > Apps` / `flatpak permission-reset`) - keeps Quick Start showing the camera's real name immediately on launch if already granted

## Related

- [Editor leftovers](/quest/m0/ux/editor-leftovers.md) - already bypasses the camera-listing wait for Wayland's Screen card
- [Delete CPU background removal, Capture Gone Dark, and rune-fx shaders](/quest/m0/prune/drop-matte-dark-and-fx.md) - deletes `ui/dark.rs`, so portal recovery must live in surviving `ui/inspector.rs` / `ui/layers.rs`
- [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465) - adds typed `devices` error handling and Quick Start retry popovers
