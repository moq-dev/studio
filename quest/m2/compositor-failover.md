# [M] Warm-standby compositor priority failover, fencing, and planned handoff

## Goal

`moq-compositor` supports `--standby` warm-standby operation and planned
bidirectional handoff: while a Primary compositor publishes `<show>/program` at
lowest route cost (`RouteOptions::with_cost(0)`) and sequences `<show>/state`,
a Standby instance runs as a zero-idle-GPU CPU watcher subscribing only to
`<show>/state` and `<show>/program` liveness. On Primary crash or media stall,
Standby promotes cleanly—bumping the fencing `epoch` on `<show>/state`
(`RouteOptions::with_identity(state_id, epoch)` so the highest `epoch` wins at
the relay), switching to the show's `safe = true` scene (or optional
`failover_scene` override) so remote MoQ guests stay live while vanished local
captures disappear, spinning up `wgpu` + encoders, and publishing
`<show>/program` with a fresh `moq_net::Identity` on the same UTC
`moq_mux::Clock` so `moq_mux::follow::Identities` viewers continue without
dropping. A returning partitioned Primary observes the higher `epoch` and yields
to follower mode (preventing split-brain clobbering), while an explicit
`Handoff` op pre-warms the target compositor before the active one steps down
for zero-gap Local ↔ Cloud switching.

Non-goals: continuous hot-standby dual GPU rendering while Primary is healthy,
external Raft/Durable Object coordination, or desktop UI buttons for handoff
(owned by [studio-namespace-adoption.md](/quest/m2/studio-namespace-adoption.md)).

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan`):

- ✅ Run Standby as a warm-standby CPU watcher (zero GPU/NVENC encode sessions
  while Primary is healthy; spin up GPU/encoders on crash or pre-warm on planned
  handoff) (rejected: continuous hot-standby dual active render, which doubles
  cloud GPU cost continuously).
- ✅ Prevent split-brain with monotonic fencing epochs: a returning Primary that
  sees `remote.epoch > local.epoch` on `<show>/state` yields automatically to
  follower mode instead of preempting and clobbering Standby's state, requiring
  an explicit planned handoff/reclaim to become active again (rejected: strict
  priority preemption).
- ✅ On crash promotion, cut/fade automatically to the show's `safe = true`
  scene (`Collection::safe()`, with an optional `failover_scene` override in
  `show.toml`), keeping remote MoQ guests live instead of leaving dead black
  boxes where the host's local captures were (rejected: staying on the active
  scene with blank missing layers).

### Failover & handoff state machine

1. **Liveness & standby watcher (`rs/moq-compositor/src/failover.rs`)**:
   - Primary publishes `<show>/program` with a fresh random `moq_net::Identity`
     at `RouteOptions::with_cost(0)` and `<show>/state` with
     `RouteOptions::with_identity(state_id, epoch)` (including a lightweight
     periodic liveness heartbeat or media-progress signal).
   - Standby starts with `--standby` (holding zero `wgpu` swapchains, zero video
     decoders, and zero hardware encode sessions):
     - Subscribes to `<show>/state` (keeping latest snapshot cached in memory).
     - Watches `<show>/program` via `moq_mux::follow::Identities` and
       metadata/group progress (detecting both immediate route retraction and
       silent media stalls past a configurable threshold, default `1500ms`).
   - Idle guarantee: while Primary is healthy, Standby opens zero media decode
     or encode sessions.

2. **Crash promotion & safe-scene transition**:
   - When `<show>/program` retracts or stalls past the failover threshold:
     1. Standby calls `Sequencer::promote(last_state, self.node_id)` to increment
        `epoch += 1` and announce `<show>/state` via
        `RouteOptions::with_identity(state_id, epoch)` (where `moq-net` routes
        the higher epoch over any lingering stale Primary route).
     2. Standby transitions `program_scene` to `failover_scene` if configured,
        else `Collection::safe()` (falling back to keeping the active scene only
        if the show defines neither), leaving all remote MoQ guest broadcasts
        active and unmuted in that scene.
     3. Standby instantiates its `wgpu` compositor, opens decoders for remote
        `<show>/in/*` sources used by the active scene, and publishes
        `<show>/program` with a fresh `moq_net::Identity` (so readers never
        splice incompatible encoder tracks across compositors) at cost `0`,
        stamped directly on UTC `moq_mux::Clock` starting with an immediate IDR
        keyframe.
   - Remote producers and `moq-compositor ctl` continue directing the promoted
     Standby seamlessly via `<show>/ops/*` under the new `epoch`.

3. **Split-brain fencing on Primary recovery**:
   - Whenever any active compositor observes a peer announcement on
     `<show>/state` carrying `epoch > self.epoch` (or equal `epoch` with a
     deterministic tie-breaker such as lexicographically higher `leader` ID):
     - It immediately steps down from active sequencing and withdraws its
       `<show>/program` route, transitioning to `Follower` mode and syncing to
       the winning `<show>/state`.
   - Returning Primary never silently overwrites Standby's post-failover cuts or
     edits.

4. **Zero-gap planned handoff (`ShowOp::Handoff` / `moq-compositor ctl handoff`)**:
   - Explicit operator handoff (`Primary → Standby` or `Standby → Primary`
     reclaim) runs a 3-step pre-warmed handshake over `<show>/state`:
     1. Active marks `pending_handoff = { target, ready: false }` in `<show>/state`.
     2. Target spins up decoders, GPU compositor, and encoders off-air (holding
        its new `<show>/program` route hidden via `RouteOptions::hidden()` or at
        a higher `RouteOptions::with_cost(...)` until cutover), aligns its
        `moq_mux::Clock` to UTC, and acknowledges readiness via `<show>/ops/<target>`.
     3. At the next GOP boundary, Target announces its fresh `<show>/program`
        broadcast at cost `0` starting with an IDR keyframe and promotes
        `<show>/state` to `epoch += 1`, while the former Active drains its final
        group, withdraws its `<show>/program` route, and returns to zero-GPU
        warm-standby watcher mode.

5. **Verification**:
   - Deterministic `kio::clock::Manual` + local `moq-relay` integration tests:
     - **Idle zero-cost**: Standby connected beside healthy Primary holds zero
       open video encoders/decoders.
     - **Crash failover**: Abruptly drop/kill Primary's session while a remote
       guest broadcast feeds the show; assert Standby promotes within the
       configured threshold, switches to `safe = true` scene, publishes continuous
       UTC-aligned video/audio on `<show>/program`, and a `moq_mux::follow::Identities`
       viewer resumes without disconnect.
     - **Split-brain fence**: Reconnect the partitioned old Primary after Standby
       processes a post-failover `Cut` op; assert the old Primary yields to
       `Follower` and Standby's scene stays on air.
     - **Planned handoff & reclaim**: Execute `Handoff` Primary → Standby and
       reclaim Standby → Primary; assert pre-warmed takeover with zero dropped
       viewer connection and clean return to zero-encoder standby.

Validation: `just ci` passes.

## Required

- [Extract UI-free rs/moq-compositor crate, headless binary, and semantic ctl CLI](/quest/m2/moq-compositor-crate.md) - provides the headless `moq-compositor` runtime and `<show>/program` UTC publishing pipeline
