# [S] Fix moq-egress stall bypass, WHIP startup timeout, redaction, and model parity

## Goal

Fix the three production regressions and the duplicate-state / incomplete-model
drift introduced in `rs/moq-egress` by `#652`:

- A missing sibling track in a catalog never disables stall detection on the
  healthy track or re-subscribes the healthy track every second.
- WHIP sessions use a connect/first-frame budget grounded in `dialer.stall`
  rather than aborting after a hardcoded 5 s `HANG_UP` window.
- `Endpoint::redact` redacts credentials without destroying ordinary error text
  when a URL carries short query parameter values such as `?v=1` or `?mode=live`.
- `Driver`'s state representation and `destination/model.rs` have genuine parity
  without a duplicated `self.state` / `self.machine.state` mirror.

Non-goals: changing `moq-egress`'s public API surface or moving WHIP/RTMP
transport logic out of `moq-dev/moq`.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- **Per-track lookup & uninterrupted stall detection
  (`rs/moq-egress/src/destination.rs:546-604, 653, 722-751`)**:
  - Change `media()` / `Monitor` refresh so lookups only subscribe to missing or
    changed tracks instead of re-requesting an already-monitored healthy track.
  - Back off failed missing-sibling lookups instead of launching a `LOOKUP = 1s`
    lookup on every `SAMPLE = 1s` tick.
  - Track lookup state per track (video vs audio) so an in-flight lookup for a
    missing sibling track never sets `looking_up = true` for the healthy track
    or skips its stall check in `Progress::sample()`.
- **WHIP startup timeout (`rs/moq-egress/src/destination.rs:564-570`)**:
  - Stop reusing `HANG_UP` (5 s) as a WHIP first-frame abort timer; base the
    startup/no-progress deadline on `self.dialer.stall` (or a dedicated budget
    that respects slow ICE/TURN/DTLS negotiation and long-GOP intervals) and
    apply consistent no-progress semantics across RTMP and WHIP.
- **Structured `Endpoint::redact` (`rs/moq-egress/src/endpoint.rs:95-160`)**:
  - Stop blindly replacing very short or non-secret query parameter values (like
    `"1"`, `"t"`, or `"live"` from `?v=1&mode=live`) across the whole error
    string, while **keeping bare long/secret query values redacted** (preserving
    `rs/moq-egress/src/test.rs:219`'s property invariant so e.g. an ingest error
    echoing `invalid token 9f8e7d6c5b` from `cam?token=9f8e7d6c5b` never leaks
    the token). Always redact full URLs, `key=value` pairs (raw and
    percent-encoded), stream keys, userinfo, and WHIP paths, and define a clear
    minimum-length/secret threshold for standalone bare query values so harmless
    error prose stays intact without leaking credentials.
- **Eliminate duplicate `State` mirror & restore honest `klaw` parity
  (`rs/moq-egress/src/destination.rs:141-217, 429, 442, 471, 607-618`,
  `rs/moq-egress/src/destination/model.rs`)**:
  - Remove the out-of-sync dual `State` mirror between `Driver.state` and
    `Driver.machine.state` (keep one authoritative state source).
  - Update `destination/model.rs` so it models dual-track `Monitor`/`Refresh`
    (instead of hardcoding `audio_unacked_since: None` at `model.rs:180`),
    missing-sibling lookup backoff without stalling suppression, drain timeout,
    and startup timeout.
- **Verification**: Add deterministic paused-clock tests in
  `rs/moq-egress/src/destination/test.rs` and `rs/moq-egress/src/test.rs`
  covering: (1) missing sibling track + stalled healthy track still triggers
  `Failure::Lost` within `dialer.stall` without re-subscribing the healthy
  track every second, (2) slow WHIP first-frame (>5 s, `< dialer.stall`) does
  not abort prematurely, (3) `?v=1&mode=live` redacts the query pair without
  corrupting `"HTTP 401: live stream rejected"` while a bare secret token
  echoed in an error (`invalid token 9f8e7d6c5b` from `cam?token=9f8e7d6c5b`,
  plus `rs/moq-egress/src/test.rs:219`) remains redacted, and (4)
  `destination/model.rs` `klaw` history passes with `.audit()`. Run `just ci`.

## Related

- [fix-studio-runtime-and-live-invariants](/quest/m0/fix-studio-runtime-and-live-invariants.md) - sibling `m0` runtime stability fixes in `moq-studio`
- [fix-studio-api-and-autosave-regressions](/quest/m0/fix-studio-api-and-autosave-regressions.md) - sibling `m0` redaction and API fixes in `moq-studio`
- [rework-heavy-models-and-prune-tautologies](/quest/m1/rework-heavy-models-and-prune-tautologies.md) - gates `moq-egress`'s `unshare -Urn` WHIP test cleanly on restricted Linux hosts
