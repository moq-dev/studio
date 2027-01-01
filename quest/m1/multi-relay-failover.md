# [M] Support hitless active-active multi-relay program publication

## Goal

Allow `moq-studio` to accept repeatable `--relay URL` flags and publish the
program broadcast simultaneously to every configured relay (active-active
hitless failover), coordinating simulcast bandwidth across connected relays via
`moq_net::bandwidth::Allocator::lowest(...)`, keeping the show `Live` as long
as at least one relay (or enabled direct destination) stays connected, and
reporting per-relay redacted status in `ApiState` / `OpsState` and `js/studio`.
`--room` (browser guests) remains pinned to the first (primary) relay in `m1`.

Non-goals: multi-relay browser guest room replication or multi-relay remote
source subscription failover (post-`m1` follow-up in [m2](/quest/m2/README.md)),
active-passive standby dialing only after primary failure (not hitless), or
changing `moq-egress` RTMP/WHIP destination failover semantics.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ accept repeatable `--relay URL` publishing simultaneously to all configured
relays (active-active via `Allocator::lowest`) with per-relay health in
`ApiState`, keeping `--room` pinned to the first relay for `m1` (rejected:
separate `--backup-relay` active-passive failover; bundling multi-relay source
subscription failover into the same PR).

Verified existing foundation on `main`:

- `rs/moq-studio/src/main.rs:147-148` currently accepts a single
  `relay: Option<url::Url>`, and `LiveHandles` (`engine/program.rs:229-236`)
  holds a single `relay: Option<moq_tokio::Connection>`.
- `rs/moq-studio/src/ladder.rs:188-213`
  (`an_idle_failover_does_not_disable_the_unread_canvas`) already proves
  `moq_net::bandwidth::Allocator::lowest([primary, backup])` against
  `ladder::Gate`, so `moq-net`'s bandwidth-coordination primitive is already in
  place.
- `rs/moq-studio/src/engine/live.rs` + `engine/live/model.rs` hold the pure
  `klaw`-verified `LiveController` state machine.

Public CLI / API impact:
- Repeatable `--relay URL` (reject duplicate identical normalized URLs at
  startup; keep single `--relay URL` working identically).
- Add per-relay status list `relays: Vec<ApiRelay>` (`url` redacted,
  `primary: bool`, `state: "off" | "connecting" | "live" | "retrying" | "failed"`,
  `error: Option<String>`) to `OpsState` / `ApiState` / `WsOps`. Keep
  `rs/moq-studio/src/api.rs`, `js/studio/src/api.ts`,
  `js/studio/src/producer/state.ts`, `contract.ts`, `README.md`, `doc/api.md`,
  and `doc/deployment.md` in lockstep.

Implementation steps:

1. **Repeatable `--relay URL` CLI parsing (`rs/moq-studio/src/main.rs`,
   `rs/moq-studio/src/engine.rs`)**:
   - Change `relay: Option<url::Url>` to `relays: Vec<url::Url>` (repeatable
     `--relay`), validating and rejecting duplicate URLs at startup.
   - Keep `follow_sources` and `guests::Joining` (`--room`) pinned to
     `relays.first()` in `m1`, and pass all configured relays into
     `engine::Launch`.
2. **Active-active multi-relay manager & `LiveController` (`rs/moq-studio/src/engine/live.rs`,
   `rs/moq-studio/src/engine/live/model.rs`, `rs/moq-studio/src/engine/program.rs`)**:
   - Track independent per-relay connection, retry backoff (`crate::retry::Retry`),
     observation task, and `bandwidth::Allocator` slots inside `LiveHandles`,
     publishing the same local `_local_origin` program broadcast to every
     connected relay concurrently (zero extra video/audio encoders).
   - Compute the shared `video_allocator` as
     `moq_net::bandwidth::Allocator::lowest(...)` over currently connected
     relays (falling back to `Allocator::unlimited()` when none are connected
     or when only local destinations/recording run) so a disconnected relay
     never starves the surviving relay's simulcast ladder.
   - Extend `LiveController` (and its `klaw` model in `engine/live/model.rs`
     with `.audit()`) to track aggregate relay health (`any_connected`,
     `any_viable`, `all_failed`) so dropping one relay while another remains
     connected keeps `LiveState::Live` without interrupting program encoding or
     active viewers, while the dropped relay reconnects cleanly in the
     background.
3. **API telemetry, UI, and docs lockstep (`rs/moq-studio/src/api.rs`,
   `js/studio/src/producer/{state.ts,topbar.ts,fake.ts}`,
   `js/studio/src/contract.ts`, `README.md`, `doc/api.md`,
   `doc/deployment.md`)**:
   - Expose `relays` in `OpsState`, `ApiState`, and `WsOps` (`ops_revision`
     updates on relay state transitions without bumping durable show
     `revision`).
   - Show per-relay status (with degraded-redundancy indicator when one relay
     is retrying while another is live) in `js/studio`'s Health popover.
   - Document repeatable `--relay` and active-active failover in `README.md`,
     `doc/api.md`, and `doc/deployment.md`.
4. **Verification**:
   - Add an in-process integration test spinning up **two** local `moq-relay`
     instances, going live with `--relay` pointing at both, verifying a viewer
     on relay A and a viewer on relay B both receive program video + audio,
     killing relay A mid-stream, and asserting `LiveState` stays `Live`, relay
     B continues receiving uninterrupted frames, and relay A recovers
     automatically when restarted.
   - Verify `engine/live/model.rs` `klaw` histories pass with `.audit()` and
     run `just ci` (including `render-sw` and `test-wire`).

## Related

- [m2](/quest/m2/README.md) - future multi-relay source and guest failover builds on this foundation
- [Fix studio guest retries, blocking feed drop, audio worker, thumbnails, and live model invariants](/quest/m0/fix-studio-runtime-and-live-invariants.md) - restores strict `LiveController` `klaw` invariants
