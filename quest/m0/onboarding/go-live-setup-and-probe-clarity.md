# [M] Make Go Live URL validation, publish-only probes, and off-air encoder checks clear

## Goal

Setting up and going live to a relay gives plain-English URL validation and
Enter-to-submit in the Go Live popover, handles publish-only relay tokens and
auth rejections cleanly instead of alarming the streamer with false "Relay not
reached" failures, guides users when no OS credential store is available, shows
the live broadcast address in the LIVE popover, and runs local encoder readiness
checks off air even before a relay is configured.

Non-goals: adding RTMP(S)/WHIP destination forms (handled in
[RTMP(S) and WHIP destinations](/quest/m0/destinations.md)), changing the
failover bandwidth allocator (handled in
[Fix failover bandwidth allocator](/quest/m0/resilience/failover-bandwidth-allocator.md)),
or changing viewer telemetry in Health (removed in
Simplify Health to local stream health only).

## Plan

Decided 2026-12-26 (maintainer, `/quest-review`):
- ✅ Reuse the startup canvas probe result and probe lazily only when Health
  Details opens, strictly separate from relay `check_of()` (rejected: running
  idle background encoder probes on every canvas change without a relay;
  dropping off-air encoder visibility).
- ✅ Treat publisher connected + viewer explicitly refused (`ViewerRejected`,
  publish-only token) as ready to go live — 1-click **Go live** with an inline
  note `"Speed test skipped (publish-only token)"` — while keeping 6 s loopback
  timeouts as amber `Unmeasured` (rejected: amber confirmation popover on every
  broadcast for publish-only tokens).

Why this matters (verified in code):

- **Raw `url::ParseError` & permissive bad schemes (`rs/moq-studio/src/ui/live.rs:750-775, 885-905`)**:
  Entering a host without a scheme surfaces Rust's raw parser wording
  `"This is not an address: relative URL without a base."`, while unsupported
  schemes (`rtmp://`, `ftp://`, `mailto:`) or host-less URLs pass `Url::parse`,
  save to `show.stream.toml`, and fail seconds later in the transport. Also,
  pressing Enter in the Go Live popover's `Relay address` or `Token` fields
  does nothing.
- **Publish-only tokens fail the loopback speed probe (`rs/moq-studio/src/uplink.rs:60-125`)**:
  `uplink::measure` opens both a `publisher` and a `viewer` connection with the
  show's relay token so it can subscribe back to its own hidden probe track. A
  standard **publish-only** token (which cannot subscribe) causes `viewer` to
  fail with 403/unauthorized (`"the probe's viewer connection ended: ..."` ->
  `Failure::Unreached`) or time out waiting for echo (`"the relay did not
  deliver the probe back within 6 s"`), leaving the Go Live button stuck on
  amber `"Relay not reached"` / `"Connection not measured"` on every launch.
  Likewise, genuine publisher auth failures (401/403) offer only **Check again**
  instead of **Open Destinations** to fix the token.
- **Opaque missing-credential-store errors (`rs/moq-studio/src/stream.rs:708, 740, 758`)**:
  On minimal Linux desktops without Secret Service (Sway, Hyprland, i3, TTY
  sessions), pasting a `?jwt=` URL or entering a token fails with raw
  `"no credential store: ..."` and no hint to start GNOME Keyring / KWallet or
  pass `--connect-token` / `MOQ_CONNECT_TOKEN`.
- **No copyable broadcast address while live (`rs/moq-studio/src/ui/live.rs:659-688`)**:
  Clicking the **LIVE 00:00:05** pill only offers `"End stream"` / `"Keep live"`
  with no display or copy button for the active relay + broadcast path.
- **Local recorders cannot see encoder backend off air (`rs/moq-studio/src/ui/live.rs:363-415`, `rs/moq-studio/src/ui/shell.rs:1630-1695`)**:
  When no relay is set, `check_of()` returns `None`, so Health Details shows
  `Encoder: not open` until a recording starts — giving new users who want to
  record locally no way to see before hitting Record whether hardware encoding
  (`nvenc`, `videotoolbox`, `vaapi`) or software fallback (`openh264`) will be
  used.

Implementation steps:

1. **Validate relay URLs upfront and wire Enter-to-submit (`rs/moq-studio/src/ui/live.rs`, `rs/moq-studio/src/ui/settings.rs`)**:
   - Share a single relay URL validator used by both the Go Live popover and
     Settings > Destinations:
     - Accept every transport scheme `moq-tokio` supports (`https`, `http`,
       `moqt`, `moql`, `ws`, `wss`, `tcp`, `tls`, and `unix` on Unix —
       matching `moq/rs/moq-tokio/src/client.rs:341-357`) and require a
       non-empty host for all non-`unix` schemes.
     - Reject missing schemes and unsupported schemes (e.g., `rtmp://`,
       `ftp://`, `mailto:`) with a clear plain-English message (for example,
       `"Start the address with https:// (such as https://relay.example/anon)."`
       and noting explicitly when an unsupported scheme like `rtmp://` is
       entered before [RTMP(S) and WHIP destinations](/quest/m0/destinations.md)
       lands).
   - Submit the Go Live popover form on Enter from either `Relay address` or
     `Token`.
2. **Classify `uplink::Failure` and handle publish-only tokens (`rs/moq-studio/src/uplink.rs`, `rs/moq-studio/src/ui/live.rs`)**:
   - Split `uplink::Failure` beyond two opaque strings into typed variants:
     - `PublishRejected(String)` (publisher connection rejected with auth /
       permission error -> offer **Open Destinations** to update token/URL, not
       just **Check again**).
     - `ViewerRejected(String)` (publisher connected cleanly, while the relay
       explicitly refused the loopback viewer connection with an auth /
       permission rejection -> identify this as a publish-only token or relay
       that blocks self-subscription, NOT `"Relay not reached"`).
     - `Unreached(String)` (DNS/TLS/connection refused/timeout on publisher,
       with concise user-facing guidance).
     - `Unmeasured(String)` (connected, e.g. WebSocket without congestion
       estimate, OR both connections came up but the loopback probe did not
       return within 6 s — keeping loopback timeouts as an amber unmeasured
       warning so congested uplinks or non-forwarding relays are never
       misdiagnosed as a publish-only token).
   - When `uplink::Failure::ViewerRejected` is returned (publisher connected
     cleanly, viewer subscription explicitly rejected), treat Go Live as ready
     for 1-click **Go live** and show an inline note `"Speed test skipped
     (publish-only token)"` instead of an amber warning wall. Keep
     `Failure::Unmeasured` (including 6 s loopback timeouts) as an amber
     warning.
3. **Actionable credential-store guidance and lazy reconnect (`rs/moq-studio/src/stream.rs`)**:
   - Change `Credentials` (`rs/moq-studio/src/stream.rs:683-690`) so a failed
     initial `open()` in `main()` does not permanently cache the error for the
     entire run: retry opening the OS credential store lazily on `set()` (and
     on `get()` when retrying after an earlier failure), so starting GNOME
     Keyring or KWallet and clicking **Save** / **Go live** succeeds
     immediately without restarting Studio.
   - Wrap the `keyring` / Secret Service failure in `stream.rs:740, 758` with
     platform-specific next steps: on Linux, mention starting a Secret Service
     daemon (GNOME Keyring or KWallet) and retrying, or passing
     `--connect-token` / `MOQ_CONNECT_TOKEN` for single-run use without
     storing the token on disk.
4. **Show live broadcast destination with Copy in the LIVE popover (`rs/moq-studio/src/ui/live.rs`)**:
   - Above `"End stream"` / `"Keep live"` in the LIVE popover, show the active
     redacted relay + broadcast path (e.g. `https://relay.example/anon / studio`)
     with a **Copy** button (confirming `"Copied"` briefly) so streamers can
     immediately verify or share where the stream is publishing.
5. **Show off-air encoder readiness without coupling into relay `check_of()` (`rs/moq-studio/src/ui/live.rs`, `rs/moq-studio/src/ui/shell.rs`, `rs/moq-studio/src/show.rs`)**:
   - Keep `check_of()` returning `None` when no relay is configured so Go Live
     never triggers the relay connection check, never shows `"Relay not
     reached"` to local-only users, and never arms a relayless stream.
   - Surface the startup canvas probe's encoder result in Health Details when
     off air without a relay, and if the user changed the canvas since the last
     probe, run an encoder-only probe lazily only when Health Details opens so
     local recorders see hardware (`nvenc`/`videotoolbox`/`vaapi`) vs software
     (`openh264`) readiness with zero idle background probes.
6. **Tests and shots**:
   - Add unit tests for relay URL validation (accepting all `moq-tokio` schemes
     including `wss://`, `moql://`, `tls://`, and rejecting `rtmp://` or
     scheme-less input), `uplink::Failure` classification (`PublishRejected` vs
     `ViewerRejected` vs loopback-timeout `Unmeasured` vs `Unreached`), and
     lazy `Credentials` reopen + error wording, plus UI harness tests for Go
     Live Enter-to-submit, LIVE popover copy button, and off-air Health
     encoder display with no relay (verifying Go Live stays on `"No relay"`).
     Update affected views in `rs/moq-studio/src/shots.rs`.

No new persistent chrome is added; all changes sit inside the existing Go Live
/ LIVE popovers, Settings > Destinations, and Health Details window.

Validation: `just ci` passes; going live with a publish-only token no longer
misreports `"Relay not reached"`; off-air Health Details shows the chosen
encoder backend without needing a relay.

## Related

- [RTMP(S) and WHIP destinations](/quest/m0/destinations.md) - extends Destinations and Go Live to non-MoQ ingests
- [Add bounded local pipeline diagnostics and failure telemetry](/quest/m0/resilience/local-pipeline-diagnostics.md) - complements off-air encoder visibility in Health Details
