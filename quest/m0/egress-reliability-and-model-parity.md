# [M] Fix moq-egress stall, catalog/WHIP bugs, redaction, and klaw model parity

## Goal

Fix all verified reliability, catalog, WHIP teardown, backoff, and redaction
bugs in `rs/moq-egress`, extract `Driver`'s pure transition & stall state
machine so the existing `destination/model.rs` (`klaw`) proves the real
production transitions rather than a diverging mirror, and add targeted
integration regression tests for every defect.

Non-goals: refactoring `moq-rtmp` or `moq-webrtc` upstream to accept
`select::Broadcast` directly (this quest hardens `moq-egress` immediately),
adding HTTP timeouts inside `moq-webrtc` itself (filed upstream as
[moq-dev/moq#15096](https://github.com/moq-dev/moq/issues/15096); this quest
adds `moq-egress`-side dial/drain guards so callers are protected right away),
or adding brand-new `proptest` suites to `moq-egress` (sequenced into `m1` in
[api-egress-and-web-verification-proofs](/quest/m1/api-egress-and-web-verification-proofs.md)
per the settled `m0`/`m1` split).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): fix all verified
`moq-egress` bugs in one cohesive `[M]` quest, extract the pure driver state
machine to close all five divergences in the existing `destination/model.rs`
`klaw` model, file [moq-dev/moq#15096](https://github.com/moq-dev/moq/issues/15096)
upstream for `moq-webrtc` HTTP client timeouts while adding `moq-egress`-side
guards now, and sequence new `moq-egress` `proptest` suites into `m1`
(rejected: blocking `moq-egress` fixes behind upstream `moq-dev/moq#15096`;
leaving `destination/model.rs` encoding the false-stall bug).

### Verified defects to fix

1. **Unrewritten non-video/audio catalog references cause `EscapingBroadcast` (`rs/moq-egress/src/egress.rs:173-196`, `rs/moq-egress/src/destination.rs:384-394, 510-519`)**:
   - `follow()` only rewrites `video`/`audio` renditions, leaving `text`,
     `thumbnail`, `json`, `binary`, `include`, and `echo` untouched when
     republished at `Path::empty()`. Any depth >= 1 broadcast with a `..`
     reference in those sections fails with `Error::EscapingBroadcast` in both
     RTMP and WHIP exporters.
   - Strip all non-`video`/`audio`/`sync` sections when building the narrowed
     `View` catalog, and skip `view.catalog.mutate` + `lookup` cancellation
     when the narrowed catalog is equal to the previous snapshot (preventing
     redundant republishes and stall-monitor starvation on unrelated catalog
     updates).
2. **`Progress::sample` false-positive stalls after silence/pause (`rs/moq-egress/src/destination.rs:430-437, 470-495, 531-539`)**:
   - `Progress.since` tracks the last *delivered* frame rather than when source
     motion first went undelivered. After a >= `stall` pause, the very first
     new frame triggers an immediate false `Failure::Lost` during normal FLV
     release buffering (`500ms`). Also, `selected()` watches only video when
     present, missing audio-only stalls when video is paused.
   - Track `unacked_since: Option<Instant>` starting when source motion is
     first observed without delivery (cleared on delivery or track switch), and
     monitor audio motion as well when video is paused.
3. **Stale catalog used on redial after backoff sleep (`rs/moq-egress/src/destination.rs:322-381, 407-450`)**:
   - `listed()` checks `self.view` completeness before draining newer
     `self.follow` updates that arrived during backoff sleep, causing redials
     to dial/negotiate with a stale catalog (or dial when renditions were
     removed).
   - Drain pending `self.follow` updates before evaluating `self.view`
     completeness in `listed()`.
4. **`Proven` recording window & `Permanent`-after-`Live` gap (`rs/moq-egress/src/destination.rs:125, 294-296, 314-317, 340`)**:
   - `self.proven.check(..., true)` is only called in `hang_up()` or lazily on
     `Rejected`, never when transitioning to `State::Live`. While `hang_up()`
     usually records proof before a replacement destination gets a network
     refusal, two gaps remain: (a) a narrow scheduling window where a fast
     refusal beats the dropped driver's wakeup into `hang_up()`, and (b) a
     previously live session that ends in `Failure::Permanent` returns
     `State::Failed` directly without calling `hang_up()`, never populating
     `proven`.
   - Record `self.proven.check(&self.target.endpoint, true)` immediately on
     entering `State::Live` (and whenever `took == true` at session end).
5. **WHIP `hang_up()` skips `DELETE` after `Update::Ended`, and pre-`Live`/post-`Ended` hangs (`rs/moq-egress/src/destination.rs:299-305, 443-456`)**:
   - When `Update::Ended` already finished `view.catalog`, `hang_up()`'s
     `view.catalog.mutate(...).is_ok() && view.catalog.finish().is_ok()`
     short-circuits and drops `publish` mid-`DELETE`.
   - Always await `kio::clock::timeout(HANG_UP, publish)` in `hang_up()` for
     WHIP regardless of whether `view.catalog` was already finished, and bound
     pre-`Live` dialing and post-`Update::Ended` session drain with timeouts so
     a silent/tarpit WHIP server enters `State::Retrying` / completes cleanly.
6. **Root broadcast (`""`) hijack & broadcast identity loss (`rs/moq-egress/src/egress.rs:69, 187-191`, `rs/moq-egress/src/destination.rs:407, 510-529`)**:
   - `View` at `Path::empty()` pins itself over `""` in `Source.pins` and
     re-resolves paths without preserving the pinned broadcast's identity.
   - Avoid pinning `View` over the origin's root `""` (or preserve pinned
     identity across `View` and `media()`) and handle literal `.`/`..` path
     segments safely.
7. **`Backoff::delay` panic, dial-time backoff reset, secret leaks, and `Endpoint` validation (`rs/moq-egress/src/dialer.rs:69-73`, `rs/moq-egress/src/destination.rs:306-309, 331, 350-353`, `rs/moq-egress/src/endpoint.rs:12-101`)**:
   - Eliminate `Duration::MAX.mul_f64(1.0)` overflow panic and tiny-`initial`
     saturation in `Backoff::delay`; measure backoff reset from `Live` uptime
     rather than dial+connect duration (with `saturating_add`).
   - Redact `hang_up()` debug logs (`self.target.endpoint.redact(error)`),
     redact `url.username()` and percent-decoded/query credentials in
     `Endpoint::redact()`, reject port `:0` and invalid opaque RTMP hostnames,
     and canonicalize trailing `/` **only on RTMP app paths** (which are
     already trimmed when parsed — never on WHIP URLs, where `/whip` and
     `/whip/` are distinct HTTP resources).

### Verification

- **Unify existing `rs/moq-egress/src/destination/model.rs` (`klaw`) with production**:
  extract `Driver`'s pure transition/stall/proven/catalog-drain state into a
  shared struct driven directly by `model.rs`, closing all five divergences
  (`unacked_since`, `Event::Lost` -> `(Retrying, proven: false)`, failed
  `media()` lookup, track-ended `None`, `seen` backoff drain, `hang_up` after
  `End`, multi-destination `Proven` handoff).
- **Targeted integration tests (`rs/moq-egress/tests/egress.rs`)**:
  regressions for all seven defects above (including WHIP `/whip` vs `/whip/`
  inequality and RTMP trailing-`/` equality).

Validation: `just ci` passes cleanly.

## Related

- [moq-webrtc: add connect and request timeouts to WHIP HTTP signaling client](https://github.com/moq-dev/moq/issues/15096) - upstream HTTP client timeout defense in depth
- [Fix LiveController video flush race, shutdown leaks, and render-loop bugs](/quest/m0/live-lifecycle-and-shutdown-hardening.md) - caller `engine/outputs.rs` interacts with `moq-egress` `Proven` and teardown
- [Add klaw, proptest, and fast-check verification suites for API, egress, store, and web](/quest/m1/api-egress-and-web-verification-proofs.md) - `m1` `proptest` suites for `Endpoint`, `Backoff`, `Progress`, and extended WHIP `DialPolicy` integration tests
