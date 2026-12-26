# [S] Make Quick Start honest across platforms and recoverable on failed sources

## Goal

Every Quick Start card and helper line accurately reflects what the current
build and desktop session can actually do, failed device listings can be
retried directly from Quick Start, and bare domains typed into Quick Start or
Add > Web page normalize or explain why they are rejected instead of silently
disabling the button.

Non-goals: bypassing the camera-listing wait for Wayland's Screen card (already
handled by [Editor leftovers](/quest/m0/ux/editor-leftovers.md)), implementing
Wayland file drag-and-drop or browser URL drag-and-drop in `winit`/`egui`, or
replacing Blitz overlays with native text (handled by
Replace Blitz/Vello HTML overlays with a simple native text layer).

## Plan

Decided 2026-12-26 (maintainer, `/quest-review`): ✅ on builds without CEF
browser sources (the Linux Flatpak, a default Windows build), turn the 4th
Quick Start card into a 1-click **Text** card (`Add text`) with no dead
web-page URL input (rejected: keeping a **Web / Text** popover with an
unavailable note).

Why this matters (verified in code):

- `rs/moq-studio/src/ui/start.rs:92-95` tells every new user `"drop any image,
  video, or web address onto the picture"`. Dropping a web address works on no
  OS (`rs/moq-studio/src/ui/drop.rs:181-190` only reads `dropped_files`, and
  `README.md:857-859` admits URL drops work nowhere and file drops do not work
  on Wayland), and web sources are unavailable on non-`cef` builds (including
  the Linux Flatpak and a default Windows build).
- `rs/moq-studio/src/ui/start.rs:146` and `193-224` (`web_popover`) never check
  `moq_scene::browser::MISSING` (unlike `rs/moq-studio/src/ui/add.rs:663-684`).
  A user of either can type a URL and click **Add the page**, only to
  fail in `rs/moq-studio/src/ui/drop.rs:768-770` with a Cargo feature error.
- `rs/moq-studio/src/ui/start.rs:138` labels `Card::Screen` `"Display or app"`,
  even though `quick_add` (`start.rs:163`, `display()`) adds only the primary
  display (`displays.first()`) or a Wayland monitor picker (`PickedDisplay`),
  never an app/window.
- `rs/moq-studio/src/ui/start.rs:124-127` disables failed `Card::Camera` /
  `Card::Screen` cards (`Sense::hover()`) with `"Unavailable"`, hides the
  reason inside a hover tooltip, and gives no retry action (unlike Add's
  `unavailable()`).
- `rs/moq-studio/src/ui/start.rs:200-210` and `rs/moq-studio/src/ui/add.rs:677-686`
  require a full `http://` or `https://` scheme via `Url::parse` and silently
  disable **Add the page** (and ignore Enter) when a user types `example.com`
  or `localhost:3000`.

Implementation steps:

1. **Make Quick Start copy honest per platform and build (`rs/moq-studio/src/ui/start.rs`)**:
   - Replace the subtitle (`start.rs:92-95`) with platform-accurate copy:
     - When file drops are supported (non-Wayland) and browser sources are
       available (`moq_scene::browser::MISSING.is_none()`): mention dropping an
       image or video file, or pasting an image or web address.
     - When file drops are unavailable (Wayland) or browser sources are absent
       (non-`cef` builds): omit the unsupported action so Quick Start never
       promises something that fails silently.
   - Change `Card::Screen`'s subtitle (`start.rs:138`) to match what clicking
     actually does: the primary display name (or `"Pick a display"` on Wayland
     portal sessions) instead of `"Display or app"`. Keep what it says while
     macOS withholds Screen Recording.
2. **Respect `moq_scene::browser::MISSING` on Quick Start's 4th card (`rs/moq-studio/src/ui/start.rs`)**:
   - When `moq_scene::browser::MISSING.is_some()` (non-`cef` builds such as the
     Linux Flatpak and a default Windows build), render the 4th card as a direct 1-click
     **Text** card (`Add text`) with no dead web-page URL popover so users are
     never invited to type a URL that is guaranteed to fail. Keep the
     **Web / Text** popover on `cef` builds.
3. **Make failed Camera/Screen cards actionable (`rs/moq-studio/src/ui/start.rs`)**:
   - When `listing.cameras` or `listing.displays` is `Err(err)` (and the error
     is retryable — e.g., permission denied or transient portal/device failure,
     not a build without capture), allow clicking the card to open a small
     popover showing the plain-English error and a **Try again** button (calling
     `self.devices.refresh(...)`) instead of dead-ending on a disabled hover
     tooltip.
4. **Normalize or explain web URLs in Quick Start and Add (`rs/moq-studio/src/ui/start.rs`, `rs/moq-studio/src/ui/add.rs`)**:
   - Extract one shared URL parser helper used by both `start::web_popover` and
     Add > Web page:
     - Trim whitespace; if the input has no scheme (`!trimmed.contains("://")`),
       prepend `http://` for local addresses (loopback `localhost` /
       `*.localhost` / `127.0.0.1` / `[::1]`, RFC 1918 / unique-local /
       link-local IPs such as `192.168.1.20:8080`, and `.local` names —
       reusing the same classification as `local()` in
       `rs/moq-studio/src/guests.rs:932-940`) and `https://` for public hosts
       before parsing.
     - Show a brief inline validation note beneath the field when non-empty
       input is still invalid (e.g., unsupported scheme like `file://` or
       missing host) instead of silently disabling **Add the page** and eating
       Enter.
5. **Update shots and UI tests (`rs/moq-studio/src/shots.rs`)**:
   - Update Quick Start UI tests to cover non-`cef` builds, failed-device retry
     popover, bare-domain normalization (both public domains -> `https://` and
     local/LAN/private IP & `.local` hosts -> `http://`), and invalid-scheme
     inline feedback, and update affected views in `shots.rs`.

No new persistent window chrome is added; all changes stay inside the existing
empty-scene Quick Start surface and Add > Web page form.

Validation: `just ci` passes; manual check on both `cef` and non-`cef` builds
confirms Quick Start makes zero false claims and bare-domain entry works.

## Related

- [Editor leftovers](/quest/m0/ux/editor-leftovers.md) - already handles the Wayland Screen card `"Looking…"` bypass
- [Show startup error dialogs, plain-English errors, and accurate vcam states](/quest/m0/onboarding/actionable-errors-and-startup-dialog.md) - replaces the underlying Cargo-feature error strings with typed retryability
