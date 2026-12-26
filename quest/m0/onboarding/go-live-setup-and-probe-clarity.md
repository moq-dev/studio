# [S] Make Go Live URL validation, publish-only probes, and live address copy clear

## Goal

Setting up and going live to a relay gives plain-English URL validation and
Enter-to-submit in the Go Live popover, handles publish-only relay tokens and
auth rejections cleanly instead of falsely alarming `"Relay not reached"`,
gives clear missing-keyring guidance, and shows a copyable broadcast address
in the LIVE popover.

Non-goals: adding RTMP(S)/WHIP destination forms (handled in
[RTMP(S) and WHIP destinations](/quest/m0/destinations.md)), changing the
failover bandwidth allocator (handled in
[Fix failover bandwidth allocator](/quest/m0/resilience/failover-bandwidth-allocator.md)),
or building lazy OS keyring reconnection loops and off-air lazy Health encoder
re-probing (dropped as over-hardening).

## Plan

Decided 2026-12-26 (maintainer `/quest-review`, trimmed in pruning pass):

- ✅ Treat publisher connected + viewer explicitly refused (`ViewerRejected`,
  publish-only token) as ready to go live — 1-click **Go live** with an inline
  note `"Speed test skipped (publish-only token)"` — while keeping 6 s loopback
  timeouts as amber `Unmeasured` (rejected: amber confirmation popover on every
  broadcast for publish-only tokens).

Why this matters (verified in code):

- **Raw `url::ParseError` & permissive bad schemes (`rs/moq-studio/src/ui/live.rs:750-775, 885-905`)**:
  Entering a host without a scheme surfaces Rust's raw parser wording
  `"This is not an address: relative URL without a base."`, while unsupported
  schemes (`rtmp://`, `ftp://`, `mailto:`) or host-less URLs pass `Url::parse`
  and fail seconds later in the transport. Pressing Enter in the Go Live
  popover's `Relay address` or `Token` fields does nothing.
- **Publish-only tokens fail the loopback speed probe (`rs/moq-studio/src/uplink.rs:60-125`)**:
  `uplink::measure` opens both a `publisher` and a `viewer` connection with the
  show's relay token. A standard publish-only token causes `viewer` to fail
  with 403/unauthorized (`Failure::Unreached`), leaving Go Live stuck on amber
  `"Relay not reached"` on every launch. Genuine publisher auth failures
  (401/403) offer only **Check again** instead of **Open Destinations**.
- **Opaque missing-credential-store errors (`rs/moq-studio/src/stream.rs:708, 740, 758`)**:
  On Linux desktops without Secret Service, entering a token fails with raw
  `"no credential store: ..."` and no mention of `--connect-token` /
  `MOQ_CONNECT_TOKEN`.
- **No copyable broadcast address while live (`rs/moq-studio/src/ui/live.rs:659-688`)**:
  Clicking **LIVE 00:00:05** offers only `"End stream"` / `"Keep live"` with no
  display or copy button for the active relay + broadcast path.

Implementation steps:

1. **Validate relay URLs upfront and wire Enter-to-submit (`rs/moq-studio/src/ui/live.rs`, `rs/moq-studio/src/ui/settings.rs`)**:
   - Share a single relay URL validator used by both the Go Live popover and
     Settings > Destinations accepting every transport scheme `moq-tokio`
     supports (`https`, `http`, `moqt`, `moql`, `ws`, `wss`, `tcp`, `tls`, and
     `unix` on Unix — matching `moq/rs/moq-tokio/src/client.rs:341-357`),
     requiring a non-empty host for non-`unix` schemes, and rejecting missing
     or unsupported schemes with plain-English copy.
   - Submit the Go Live popover form on Enter from either `Relay address` or
     `Token`.
2. **Classify `uplink::Failure` and handle publish-only tokens (`rs/moq-studio/src/uplink.rs`, `rs/moq-studio/src/ui/live.rs`)**:
   - Split `uplink::Failure` into typed variants:
     - `PublishRejected(String)` (auth/permission error on publisher -> offer
       **Open Destinations** alongside **Check again**).
     - `ViewerRejected(String)` (publisher connected cleanly, viewer
       explicitly refused with auth/permission error -> ready for 1-click
       **Go live** with inline note `"Speed test skipped (publish-only token)"`).
     - `Unreached(String)` (DNS/TLS/connection refused/timeout on publisher).
     - `Unmeasured(String)` (connected, e.g. WebSocket without congestion
       estimate, or 6 s loopback timeout -> amber warning).
3. **Plain-English missing-credential-store copy (`rs/moq-studio/src/stream.rs`)**:
   - Wrap missing-keyring errors in `stream.rs:740, 758` with a concise hint
     telling the user to start a system keyring and restart Studio (since
     `Credentials::system()` opens once at startup), or pass `--connect-token`
     / `MOQ_CONNECT_TOKEN` for the primary relay (noting failover tokens use
     `MOQ_FAILOVER_TOKEN` once
     [Fix CLI flag contradictions, upfront validation, and help clarity](/quest/m0/onboarding/cli-flags-and-help-cleanup.md)
     lands).
4. **Show live broadcast destination with Copy in the LIVE popover (`rs/moq-studio/src/ui/live.rs`)**:
   - Above `"End stream"` / `"Keep live"`, show the active redacted relay +
     broadcast path with a **Copy** button confirming `"Copied"` briefly.
5. **Tests and shots**:
   - Add unit tests for relay URL validation and `uplink::Failure`
     classification (`PublishRejected`, `ViewerRejected`, `Unmeasured`,
     `Unreached`), plus UI tests for Enter-to-submit and LIVE popover Copy.
     Update affected views in `rs/moq-studio/src/shots.rs`.

No new persistent chrome is added; all changes sit inside the existing Go Live
/ LIVE popovers and Settings > Destinations.

Validation: `just ci` passes; going live with a publish-only token no longer
misreports `"Relay not reached"`.

## Related

- [RTMP(S) and WHIP destinations](/quest/m0/destinations.md) - extends Destinations and Go Live to non-MoQ ingests
