# [S] Fix Super/Win hotkey modifier, unfocused hotkey repaints, and Wayland clipboard

## Goal

The `Super`/`Win` hotkey modifier works end-to-end on Linux and Windows
(capture, labels, and hotkey registration), global hotkey presses immediately
wake and repaint unfocused Studio windows, and Linux Wayland compositors
supporting `data-control` paste clipboard images/files natively via `arboard`.

Non-goals: replacing `global-hotkey` on Windows/macOS (owned by
[Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md)),
forwarding `Super`/`Win` into CEF browser-source interaction (`interact.rs`
reads `egui`'s own `input.modifiers`), implementing Wayland file drag-and-drop
in `winit 0.30`, or speculative Wayland GlobalShortcuts portal
parenting/live-sync and X11 grab/modifier-map heuristics (dropped as
over-hardening).

## Plan

Why this matters (verified in code):

- **`Super`/`Win` modifier silently dropped on Linux & Windows (`rs/moq-studio/src/hotkeys.rs:91-118, 219-231`)**:
  `Keyboard::modifiers()` (`hotkeys.rs:224`) sets
  `mac_cmd: mac && state.super_key()`, silently stripping `Super`/`Win` on
  Linux and Windows even though `hotkeys/native.rs:155`, `hotkeys/x11.rs:230`,
  `hotkeys/portal.rs:132, 164`, and `control.rs:1447` all expect `mac_cmd` to
  carry Super/Win. Likewise, `Binding::shown` and `Binding::caps`
  (`hotkeys.rs:91-118`) delegate to `egui::ModifierNames`, which emits an empty
  string for `MAC_CMD` when `!mac`.
- **Global hotkeys never wake idle UI (`rs/moq-studio/src/hotkeys.rs:438-475`)**:
  The global hotkey dispatch thread mutates scenes, mutes, and `controls.fired`
  without calling `ctx.request_repaint()`, leaving tally and status frozen on a
  second monitor (especially once
  [Event-driven UI repaints and diffed thumbnail sync](/quest/m0/perf/idle-ui-repaints.md)
  lands).
- **Wayland image/file clipboard paste broken without XWayland focus (`rs/moq-studio/Cargo.toml:50`)**:
  `arboard` omits `"wayland-data-control"` on Linux, so pasting images or file
  lists fails on wlroots/Sway/Hyprland, KDE Plasma, and COSMIC when XWayland
  does not hold focus (while compositors without `data-control` such as GNOME
  continue falling back to X11/XWayland).

Implementation steps:

1. **Fix `Super`/`Win` modifier end-to-end and wake UI on hotkey fire (`rs/moq-studio/src/hotkeys.rs`, `rs/moq-studio/src/control.rs`)**:
   - Store `state.super_key()` in `mac_cmd` on all platforms (preserving serde
     compatibility with existing saved bindings) and format it in
     `Binding::shown` / `Binding::caps` (`hotkeys.rs:91-118`) as `"Cmd"` on
     macOS, `"Win"` on Windows, and `"Super"` on Linux instead of delegating
     `MAC_CMD` to `egui::ModifierNames` when `!mac`.
   - Pass a cloned `egui::Context` into `Hotkeys::new`'s dispatch thread
     (`hotkeys.rs:438`) and call `ctx.request_repaint()` after firing an
     action.
2. **Enable Wayland `data-control` clipboard support (`rs/moq-studio/Cargo.toml`)**:
   - Add `"wayland-data-control"` to `arboard` features on Linux (keeping
     X11/XWayland fallback intact for X11 sessions and GNOME Mutter).
3. **Tests**:
   - Add unit tests covering `Super`/`Win`/`Cmd` modifier capture and keycap
     formatting across Linux/Windows/macOS.

No new persistent window chrome is added.

Validation: `just ci` passes; manual check on a `data-control` Wayland
compositor confirms image clipboard paste and working `Super+<key>` /
`Win+<key>` bindings.

## Hosts

- linux - verifies Wayland clipboard paste and `Super+<key>` bindings
- windows - verifies `Win+<key>` hotkey modifier capture, labels, and registration

## Related

- [Replace global-hotkey with direct Win32 and macOS Carbon calls](/quest/m0/deps/replace-global-hotkey.md) - consumes the fixed `Super`/`Win` modifier on Windows `RegisterHotKey` (`MOD_WIN`)
- [Event-driven UI repaints and diffed thumbnail sync](/quest/m0/perf/idle-ui-repaints.md) - relies on `ctx.request_repaint()` from background hotkey triggers
