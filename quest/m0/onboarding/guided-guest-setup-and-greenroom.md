# [M] Add in-app guest key generation, relay protocol feedback, and join-page pre-flight

## Goal

A streamer can set up a guest room from Settings > Guests with one click to
generate a room key (and copy the public key + relay setup snippet) without
installing `moq-cli`, `room.guests.toml` updates write durably through
`autosave::write_file` so power loss cannot wipe removed-guest bans, the
streamer gets an actionable error when the relay does not support the guest
token-renewal protocol version, sees confirmation when copying a guest link
(with no stale "Mix" labels), and guests get a pre-join camera/mic preview,
device selector, and clear waiting state on `js/join` before going live into
the show.

Non-goals: fixing join-page renewal stream retries or WebCodecs/playback error
reporting (handled in
[Fix guest join-page renewal recovery and WebCodecs/playback error reporting](/quest/m0/resilience/join-page-errors-and-renewal-recovery.md)),
hosting a turnkey relay service outside this repository, or removing the Mix
page itself (handled in [Audio is layers](/quest/m0/ux/audio-layers.md)).

## Plan

Decided 2026-12-26 (maintainer, `/quest-review`): ✅ save generated private
room keys directly under `<data_dir>/keys/<sanitized-room>-<short-random-id>.jwk`
with `create_new(true)` and mode `0600` on Unix, keeping **Choose** for custom
paths (rejected: prompting with a Save File dialog on every generate, which
adds friction and risks committing private keys beside `show.toml`).

Why this matters (verified in code):

- **External CLI wall to invite a guest (`rs/moq-studio/src/ui/settings.rs:1271-1285`)**:
  Settings > Guests tells the user to run
  `moq auth generate --root <relay path>/<room> --publish '' --subscribe ''` in
  an external CLI — even though `moq-studio` already depends on `moq-auth`
  directly (`rs/moq-studio/Cargo.toml:94`)! Worse, the inline hint omits
  `--algorithm ES256`, `--public-dir` / `moq auth serve`, and the relay's
  required `--listen-version moq-lite-07-wip` flag.
- **Unexplained `moq-lite-07-wip` version mismatch (`rs/moq-studio/src/guests.rs:1080-1085`)**:
  Studio hardcodes `client.version = vec![LITE_07.parse()?]` for the guest room
  session. Connecting to a relay that does not enable `moq-lite-07-wip` fails
  with a raw transport version-negotiation error that never tells the user what
  relay flag or relay version is missing.
- **Zero copy feedback and stale Mix copy (`rs/moq-studio/src/ui/add.rs:1033, 1071, 1443`)**:
  Clicking **Copy link** in Add > Guests copies the URL with no `"Copied"`
  confirmation or toast, and guest audio hints still refer to `"Muted in Mix"`
  / `"leaving Mix's mute as it is"`.
- **No pre-join greenroom on `js/join` (`js/join/index.html:18-36`, `js/join/src/index.ts`)**:
  Before clicking **Join**, the guest sees only text (`"You are joining as
  ..."`) with no camera preview, no microphone level check, and no camera/mic
  device selector — so a guest with the wrong webcam or muted mic joins blind.
  Once joined, while the host is off air or not sending video yet, `#show` is a
  solid black canvas with no `"Waiting for host…"` indicator.

Implementation steps:

1. **In-app room key generation (`rs/moq-studio/src/ui/settings.rs`, `rs/moq-studio/src/guests.rs`)**:
   - Add a **Generate key** button beside **Choose** in Settings > Guests (using
     the existing `moq-auth` crate dependency to generate an ES256 JWK key pair
     and extract its public JWK).
   - Require both a configured relay URL (so `<relay path>` is known) and a
     non-empty room name before enabling **Generate key** (showing a tooltip
     explaining what is missing when disabled), and scope the generated key
     explicitly to `root = <relay path>/<room>`, `publish = [""]`,
     `subscribe = [""]` so it passes `check_scope` (`rs/moq-studio/src/guests.rs:944`).
   - Persist the private key directly under
     `<data_dir>/keys/<sanitized-room>-<short-random-id>.jwk` opened with
     `create_new(true)` and mode `0600` on Unix (creating `<data_dir>/keys`
     with mode `0700` on Unix) so generating a key for another show that also
     uses room `guests` can never overwrite an existing show's private key, and
     fill `form.key` automatically (keeping **Choose** for users who prefer a
     custom key path).
   - Show a collapsible/compact **"Relay setup"** block whenever a room key is
     configured, displaying the public key (with a **Copy public key** button)
     and the exact relay authorization note (including `--listen-version
     moq-lite-07-wip` while `LITE_07` is required), so a streamer or their
     relay operator can finish setup without hunting through `README.md`.
   - Also replace the duplicate unsynced `guests::replace` helper
     (`rs/moq-studio/src/guests.rs:164-174`) with `crate::autosave::write_file`
     so `room.guests.toml` updates fsync file and parent directory metadata
     atomically (preventing power loss from leaving a 0-byte file that clears
     removed guest bans).
2. **Actionable error when relay lacks `moq-lite-07-wip` (`rs/moq-studio/src/guests.rs`, `rs/moq-studio/src/ui/settings.rs`)**:
   - When the guest room's session dial fails due to ALPN/version negotiation
     mismatch against `LITE_07`, wrap the surfaced room error with a plain
     explanation that the relay does not support guest token renewal yet
     (`moq-lite-07-wip`).
3. **Copy link confirmation and clean guest audio copy (`rs/moq-studio/src/ui/add.rs`)**:
   - Show brief `"Copied"` button feedback (or toast) when **Copy link**
     (`ui/add.rs:1443`) is clicked.
   - Update stale `"Muted in Mix"` / `"leaving Mix's mute as it is"` wording
     (`ui/add.rs:1033, 1071`) to match the studio's sound/audio terminology
     (aligning with [Audio is layers](/quest/m0/ux/audio-layers.md)).
4. **Opt-in pre-join greenroom and waiting state on `js/join` (`js/join/index.html`, `js/join/src/index.ts`, `js/join/src/index.css`)**:
   - Respect `js/join/src/index.ts:119` (mobile browsers require a user gesture
     before opening camera/mic): do NOT auto-request camera or microphone on
     page load. Instead, add an explicit **"Check camera & mic"** button on
     `#ready` that opens a local preview + camera/microphone `<select>` pickers
     (via `navigator.mediaDevices.enumerateDevices()`, updating on
     `devicechange`) and pre-join mute/camera toggles, carrying the chosen
     devices and toggle states into the live room publish when **Join** is
     clicked, while keeping **Join** directly usable without opening the
     preview first.
   - Overlay a clean `"Waiting for host…"` status label over `#show` until the
     first return-feed video frame renders (and when the host broadcast ends),
     instead of leaving an unexplained black rectangle.
5. **Tests**:
   - Add Rust unit tests for in-app ES256 key generation (verifying scope
     passes `check_scope` for `<relay path>/<room>`, round-tripping through
     `moq_auth::Key::from_file`, `create_new` collision avoidance across two
     shows using the same room name, and `0600` permissions on Unix),
     version-mismatch error wrapping, and UI harness tests for **Copy link**
     feedback.
   - Run `bun test`, `bun run check`, and `bun run build` in `js/join`.

No new persistent studio window chrome is added; key generation lives inside
Settings > Guests, copy feedback lives on the existing button, and greenroom
controls live on the web join page.

Validation: `just ci` plus `js/join` `bun test` / `bun run check` / `bun run
build` pass; a new user can configure a guest room end-to-end without running
`moq auth generate`.

## Related

- [Fix guest join-page renewal recovery and WebCodecs/playback error reporting](/quest/m0/resilience/join-page-errors-and-renewal-recovery.md) - handles token renewal retries and WebCodecs/playback errors on `js/join`
- [Audio is layers](/quest/m0/ux/audio-layers.md) - removes the Mix page referenced by `ui/add.rs:1033, 1071`
- [Pin current moq](/quest/m0/pin-moq.md) - updates `@moq/room` used by `js/join`
