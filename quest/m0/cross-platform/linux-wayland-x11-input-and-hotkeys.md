# [M] Fix Wayland clipboard, Super/Win hotkey modifier, GlobalShortcuts portal sync, and X11 grab bugs

## Goal

Image and file clipboard paste works natively on Wayland compositors that
expose `zwlr_data_control_manager_v1` / `ext_data_control_manager_v1`
(wlroots/Sway/Hyprland, KDE Plasma, COSMIC) without needing focused XWayland;
the `Super`/`Win` hotkey modifier works cleanly on Linux and Windows (capture,
storage, keycap labels, browser-source interaction, and platform
registration); global hotkey presses wake idle Studio windows immediately;
Wayland's GlobalShortcuts portal dialog is parented to the live window, tracks
live shortcut edits from desktop settings, and validates session handles; X11
hotkey grabs never stick after missed `KeyRelease` events or non-default
modifier maps; and Wayland screen-picker detection checks the actual window
backend instead of empty `WAYLAND_DISPLAY=""`.

Non-goals: replacing `global-hotkey` on Windows/macOS (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
adding the Wayland GlobalShortcuts **Ask desktop again** retry button (planned
in [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465)),
implementing Wayland file drag-and-drop in `winit 0.30`, or building a custom
focused-surface `wl_data_device` image-paste protocol client for GNOME Mutter
(which does not expose `data-control` to regular apps and continues falling
back to XWayland through `arboard`).

## Plan

Why this matters (verified in code):

- **Super/Win modifier silently dropped on Linux & Windows (`rs/moq-studio/src/hotkeys.rs:91-118, 219-231`, `rs/moq-studio/src/interact.rs:550`)**:
  - `Keyboard::modifiers()` (`hotkeys.rs:224`) sets
    `mac_cmd: mac && state.super_key()`. On Linux and Windows (`mac == false`),
    `mac_cmd` is always `false`, silently stripping `Super`/`Win` whenever a
    user records a hotkey or presses a focused hotkey — even though
    `hotkeys/native.rs:155` (`Modifiers::META`), `hotkeys/x11.rs:230`
    (`ModMask::M4`), `hotkeys/portal.rs:132, 164` (`logo+`/`LOGO+`),
    `control.rs:1447` (`ModifiersState::SUPER`), and `interact.rs:550`
    (`meta: modifiers.mac_cmd`) all read `mac_cmd` expecting the Super/Win key.
  - Furthermore, `Binding::shown` and `Binding::caps` (`hotkeys.rs:91-118`)
    format modifiers via `egui::ModifierNames::NAMES.format(&one, mac)`,
    which emits an empty string for `egui::Modifiers::MAC_CMD` whenever
    `mac == false`!
- **Global hotkeys never wake idle UI (`rs/moq-studio/src/hotkeys.rs:438-475`)**:
  The global hotkey dispatch thread mutates scenes, mutes, and
  `controls.fired`, but never calls `ctx.request_repaint()`. On a second
  monitor while gaming (and especially once
  [Pause idle UI repaints](/quest/m0/perf/idle-ui-repaints.md) lands), the
  studio's tally/scene highlight and status toast stay frozen until the user
  moves the mouse into Studio.
- **Wayland image/file clipboard paste broken on `data-control` compositors without XWayland focus (`rs/moq-studio/Cargo.toml:50`, `rs/moq-studio/src/ui/drop.rs:482-495`)**:
  `arboard` is configured with `default-features = false, features = ["image-data"]`,
  omitting `"wayland-data-control"`. Because Studio opens a native Wayland
  window (`eframe` `wayland` feature), XWayland does not own focus; on pure
  Wayland or compositors supporting `zwlr_data_control`/`ext_data_control`
  (wlroots/Sway/Hyprland, KDE Plasma, COSMIC) where background X11 clipboard
  reads are unavailable or restricted, pasting images or file lists via
  `arboard` fails. (On GNOME Mutter, which omits `data-control`, `arboard`
  falls back to X11/XWayland as before.)
- **Wayland GlobalShortcuts portal gaps (`rs/moq-studio/src/hotkeys/portal.rs:64-118`)**:
  1. `portal.bind_shortcuts(&session, &shortcuts, None, ...)` (`portal.rs:82`)
     passes `None` instead of `WindowIdentifier`, leaving the desktop shortcut
     binding dialog unparented on Wayland and Flatpak.
  2. `run()` never listens to `portal.receive_shortcuts_changed()`, so editing
     or clearing a Studio shortcut in GNOME/KDE Settings leaves Studio's
     Settings > Hotkeys display (`Reach::Desktop`) permanently stale until
     restart.
  3. `activated.next()` (`portal.rs:99`) does not verify
     `event.session_handle() == session.path()`, risking stale activations
     across session recreation.
- **X11 grab & modifier-mapping bugs (`rs/moq-studio/src/hotkeys/x11.rs:94-116, 206-235`)**:
  1. `held: HashSet<u8>` (`x11.rs:78`) is never cleared when `hear()`
     re-grabs keys or when a `KeyRelease` is missed (screen lock, VT switch,
     another client grabbing the keyboard), permanently swallowing future
     presses of that keycode.
  2. `locks()` (`x11.rs:212`) hardcodes `ModMask::M2` for NumLock and
     `modifiers()`/`mask()` (`x11.rs:207, 230`) hardcode `M1`/`M4` for
     Alt/Super instead of reading X11's actual modifier mapping
     (`get_modifier_mapping`) and refreshing on `MappingNotify`.
- **Empty `WAYLAND_DISPLAY=""` & backend mismatch (`rs/moq-studio/src/devices.rs:113`, `rs/moq-studio/src/ui.rs:2743`)**:
  `devices::system_picker()` checks `std::env::var_os("WAYLAND_DISPLAY").is_some()`,
  treating `WAYLAND_DISPLAY=""` as Wayland (contradicting
  `rs/moq-scene/src/browser/mod.rs:235`'s `!value.is_empty()`) and ignoring
  when Studio actually opened an X11 window (e.g. `WINIT_UNIX_BACKEND=x11`,
  whereas `hotkeys.rs:648` checks `RawWindowHandle::Wayland` directly).

Implementation steps:

1. **Fix `Super`/`Win` modifier end-to-end and wake UI on hotkey fire (`rs/moq-studio/src/hotkeys.rs`, `rs/moq-studio/src/interact.rs`, `rs/moq-studio/src/control.rs`)**:
   - Store `state.super_key()` in `mac_cmd` on all platforms (keeping serde
     compatibility with existing saved bindings, or introducing an explicit
     `meta` flag serialized compatibly) and format it in `Binding::shown` /
     `Binding::caps` (`hotkeys.rs:91-118`) as `"Cmd"` on macOS, `"Win"` on
     Windows, and `"Super"` on Linux instead of delegating `MAC_CMD` to
     `egui::ModifierNames` when `!mac`. Ensure `egui` in-window shortcuts
     still respect `command` (`Cmd` on macOS, `Ctrl` elsewhere) without
     confusion.
   - Pass a cloned `egui::Context` into `Hotkeys::new`'s dispatch thread
     (`hotkeys.rs:438`) and call `ctx.request_repaint()` after firing an
     action so UI tally/status updates immediately while Studio is unfocused.
2. **Enable Wayland `data-control` clipboard support (`rs/moq-studio/Cargo.toml`)**:
   - Add `"wayland-data-control"` to `arboard` features on Linux (keeping
     X11/XWayland fallback intact for X11 sessions and compositors without
     `zwlr_data_control`/`ext_data_control`, such as GNOME Mutter).
3. **Harden Wayland GlobalShortcuts portal (`rs/moq-studio/src/hotkeys/portal.rs`, `rs/moq-studio/src/hotkeys.rs`)**:
   - Capture an `ashpd::WindowIdentifier` from the live `eframe::Frame`
     handle on the window thread (via `raw-window-handle`, already a direct
     dep) and pass `identifier.as_ref()` to `portal.bind_shortcuts(...)`
     (`portal.rs:82`).
   - Subscribe to `portal.receive_shortcuts_changed()` inside `run()`'s
     `tokio::select!`, filtering both `activated` and `shortcuts_changed` by
     `event.session_handle() == session.path()`, and update `Reach::Desktop`
     + call `ctx.request_repaint()` live whenever the desktop changes triggers.
4. **Fix X11 `held` reset and dynamic modifier map (`rs/moq-studio/src/hotkeys/x11.rs`)**:
   - Share/clear `held` whenever `hear()` re-grabs keys (and discard stale
     presses or query `query_keymap` on focus/mapping changes so a missed
     `KeyRelease` can never permanently swallow a bound key).
   - Resolve `Alt`, `Super`, and `NumLock` modifier masks dynamically from
     the X server's modifier map (`get_modifier_mapping` + keysym lookup for
     `XK_Alt_L`/`XK_Super_L`/`XK_Num_Lock`) instead of hardcoding `M1`/`M2`/`M4`,
     and refresh grabs when `Event::MappingNotify` arrives.
5. **Fix Wayland picker detection (`rs/moq-studio/src/devices.rs`, `rs/moq-studio/src/ui.rs`)**:
   - Fix `devices::system_picker()` to reject empty `WAYLAND_DISPLAY=""` and
     check the actual active window backend (`RawWindowHandle::Wayland`) when
     a window is open (falling back to non-empty `WAYLAND_DISPLAY` only in
     headless/pre-window code paths, respecting `WINIT_UNIX_BACKEND=x11`).
6. **Tests**:
   - Add unit tests covering `Super`/`Win`/`Cmd` modifier capture, keycap
     formatting on Linux/Windows/macOS, `portal::by_id` + session-handle
     filtering, X11 modifier-map resolution & `held` clearing on regrab, and
     `system_picker()` with empty `WAYLAND_DISPLAY=""`.

No new persistent window chrome is added.

Validation: `just ci` passes; manual verification on a `data-control` Wayland
compositor (such as Sway or KDE Plasma) confirms image clipboard paste without
XWayland focus, parented GlobalShortcuts dialog, live trigger updates when
edited in desktop Settings, and working `Super+<key>` bindings on Linux and
Windows.

## Hosts

- linux - exercises Wayland clipboard, GlobalShortcuts portal, and X11 grabs/modifier map
- windows - verifies `Win+<key>` hotkey modifier capture, labels, and registration

## Related

- [Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md) - consumes the fixed `Super`/`Win` modifier on Windows `RegisterHotKey` (`MOD_WIN`)
- [Pause idle UI repaints](/quest/m0/perf/idle-ui-repaints.md) - relies on `ctx.request_repaint()` from background hotkey triggers
- [moq-dev/studio#465](https://github.com/moq-dev/studio/pull/465) - adds the **Ask desktop again** retry button on declined Wayland GlobalShortcuts sessions
