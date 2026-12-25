# [S] Follow all connected failover relays with Allocator::lowest

## Goal

When streaming to both a primary and a failover relay, `Engine::lift` combines
every dialed relay connection's bandwidth allocator with
`moq_net::bandwidth::Allocator::lowest(...)` instead of pinning
`connections[0].allocator()`, so failing over to the backup relay keeps video
ladder adaptation, audio bitrate reservations, and health grants responsive to
the serving relay's link.

Non-goals: dynamic inbound listener allocator sets (tracked upstream in
[moq-dev/moq#12781](https://github.com/moq-dev/moq/issues/12781)) or retrying
relays that failed their initial dial.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`): ✅ adopt upstream
`moq_net::bandwidth::Allocator::lowest` (already landed on `moq-dev/moq`
`main` at `rs/moq-net/src/model/bandwidth.rs:495`) once
[Pin current moq](/quest/m0/pin-moq.md) lands, instead of building a custom
multi-relay wrapper inside `moq-studio` (rejected: duplicating allocator
aggregation locally).

Why this matters:

- `Engine::lift` (`rs/moq-studio/src/engine/air.rs:372`) unconditionally binds
  `let bandwidth = connections[0].allocator();`.
- Because a relay whose initial dial fails is never retried, when the primary
  relay (`connections[0]`) fails and `dial()` succeeds on the failover relay
  (`connections[1]`), every video rendition, audio track, and health grant
  stays bound to the dead primary allocator for the entire broadcast.
- `moq-net`'s `Allocator::lowest` already handles per-track multi-connection
  grants, dropping out connections that have no readers or fail while keeping
  every live serving connection's congestion estimate active.

Implementation steps:

1. **Combine relay allocators in `Engine::lift` (`rs/moq-studio/src/engine/air.rs`)**:
   - Replace `connections[0].allocator()` with:
     - `connections[0].allocator()` when `connections.len() == 1`, or
     - `bandwidth::Allocator::lowest(connections.iter().map(moq_tokio::Connection::allocator))`
       when multiple relays are dialed.
2. **Verify health uplink reporting on failover (`rs/moq-studio/src/health.rs`, `rs/moq-studio/src/engine/air.rs`)**:
   - Confirm that when `connections[0]` is `Failed`/`Disconnected` and
     `connections[1]` is `Connected`, `health::Local` / `Uplink` reports the
     serving failover relay's grants and transport metrics rather than
     staying blank on `connections[0]`.
3. **Tests**:
   - Add an integration test in `engine/air.rs` (or `engine.rs`) with an
     unreachable primary relay and a live local failover relay verifying that
     `go_live()` succeeds, video and audio grants become active on the
     failover relay, and health reports the serving relay.

Validation: `just ci` passes.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings in `moq_net::bandwidth::Allocator::lowest` from `moq-dev/moq` `main`

## Related

- [Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard](/quest/m0/resilience/lift-rollback-and-go-live-guard.md) - sibling `engine/air.rs` hardening
- [Studio destinations](/quest/m0/destinations.md) - multi-destination egress built on the same program broadcast
