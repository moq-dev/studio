# [M] Warm-standby compositor priority failover, fencing, and planned handoff

## Goal

`moq-compositor` supports `--standby` warm-standby operation and quiesced
planned bidirectional handoff over `moq-lite-07` with explicit operator tokens:
while a Primary compositor publishes `<show>/program` and `<show>/ctl/state`
under deterministic per-show `moq_net::Identity` values at `epoch`, a Standby
instance runs as a zero-idle-GPU CPU watcher connected to every relay the show
publishes to, verifying its local `--assets` copy of safe-scene files and
measuring program clock offset. Only when Standby is **armed** for the current
epoch (having observed both `last_state.lifecycle == Live` and live
`<show>/program` progress in that same epoch) and `<show>/program` retracts or
stalls across **all** configured relays while Standby holds a continuously
connected relay session for the full threshold, Standby promotes cleanly—bumping
`epoch += 1` on both `<show>/ctl/state` and `<show>/program`
(`RouteOptions::with_identity` over `moq-lite-07` so the relay and cluster
unconditionally supersede stale lower-epoch routes), switching to
`failover_scene` or `Collection::safe()` while preserving every source's
`muted`/audio settings and `Media` loop/restart flags verbatim, never opening
host-owned devices of another node, and continuing media PTS smoothly past
`last_program_pts` even under multi-second host clock skew. Pre-live off-air
state and clean shutdown (`lifecycle == Offline`) never arm or trigger takeover,
a returning partitioned Primary sees the higher `epoch` and yields to follower
mode, and planned `Handoff` quiesces ops at a terminal `final_seq` and
pre-warms Target off-air before cutover.

Non-goals: continuous hot-standby dual GPU rendering while Primary is healthy,
external Raft/Durable Object coordination, publishing local host captures to
`<show>/in/<node>/<source>` (deferred to keep consistent with the 2026-12-10
prune), hosted guest room token renewal or cloud mix-minus, or desktop UI
buttons for handoff (owned by
[studio-namespace-adoption.md](/quest/m2/studio-namespace-adoption.md)).

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` and `/quest-review`):

- ✅ Run Standby as a warm-standby CPU watcher (zero GPU/NVENC encode sessions
  while Primary is healthy; spin up GPU/encoders on crash or pre-warm on planned
  handoff) (rejected: continuous hot-standby dual active render).
- ✅ Require `moq-lite-07` on all compositor-to-relay (and cluster
  relay-to-relay) links and fence both `<show>/ctl/state` and `<show>/program`
  with deterministic per-show `moq_net::Identity` values (`state_id`,
  `program_id`), `RouteOptions::with_identity(id, epoch)`, per-epoch media
  track names (`v-e{epoch}.*`, `a-e{epoch}.*`), and shared `clock_origin`
  adopted via `moq_mux::catalog::Config::with_catalog` (rejected: default
  `moq-lite-06` where identities/epochs do not cross the wire;
  `<show>/program/<epoch>` paths breaking standard `hang` viewers; cost-only
  ranking).
- ✅ Prevent split-brain with monotonic fencing epochs: a returning Primary that
  sees `remote.epoch > local.epoch` on `<show>/ctl/state` yields automatically
  to follower mode instead of preempting and clobbering Standby's state
  (rejected: strict priority preemption).
- ✅ On crash promotion, switch automatically to `failover_scene` (if set) or
  `Collection::safe()`, preserving every source's `muted`, `gain`, `pan`, and
  `delay` values verbatim from the last `ShowState` snapshot (rejected: leaving
  vanished local layers blank; unmuting muted or panic-silenced guests).

### Failover & handoff state machine

1. **Liveness, multi-relay guard, asset readiness, and clock tracking (`rs/moq-compositor/src/failover.rs`)**:
   - Standby starts with `--standby --assets <show-dir>` (and every show relay
     URL + operator token: primary plus optional `--failover` relays), refusing
     startup if any relay lacks `moq-lite-07`, lacks a verified operator `Grant`
     covering `<show>/ctl/`, or permits an unauthenticated probe to access
     `<show>/ctl/`:
     - Holds zero `wgpu` swapchains, zero video decoders, and zero hardware
       encode sessions while Primary is healthy.
     - Subscribes to `<show>/ctl/state` across all configured show relays and
       watches `<show>/program` catalog/group progress (without decoding video)
       to track: (a) `last_seen_catalog_ts`, (b) `last_observed_program_pts`,
       and (c) the smoothed host clock offset
       `delta = observed_program_pts - standby_clock.now()`.
     - Verifies every `Image`/`Media` asset referenced by `failover_scene` or
       `Collection::safe()` exists under `--assets` with matching `sha256`
       (rejecting absolute paths and `..` traversal); reports missing/mismatched
       assets loudly in standby readiness and refuses `HandoffReady` until fixed.
   - **Arming, Standby partition, relay restart, clean-end, and multi-relay guards**:
     - Arm crash-failover for an `epoch` **only after** Standby has observed
       both `last_state.lifecycle == Live` AND at least one `<show>/program`
       catalog/media group in that same `epoch`. Disarm immediately whenever
       `last_state.lifecycle == Offline` (before the first Go live, or after
       clean End stream / quit / `SIGTERM`).
     - Track connectedness of every configured relay session via
       `moq_tokio::connection::Monitor`. Advance the crash-promotion countdown
       (default `1500ms`) *only* while armed for the current `epoch`,
       `<show>/program` is retracted/stalled on **every** configured relay, AND
       Standby has stayed continuously `Connected` on at least one relay for
       the entire threshold.
     - Any Standby-side disconnect, reconnect, or relay restart resets the
       countdown and applies a post-reconnect route-discovery grace window so a
       Standby network blip or relay restart never deposes a healthy Primary.
     - If Primary loses relay 1 while staying live on failover relay 2, Standby
       observes `<show>/program` healthy on relay 2 and does NOT promote.

2. **Crash promotion & safe-scene transition**:
   - When the guards above clear (armed in current `epoch`,
     `lifecycle == Live`, `<show>/program` gone or stalled on all relays across
     a continuously connected threshold):
     1. Compute `next_epoch = max(last_state.epoch, persisted_epoch) + 1` and
        persist it atomically in `--state-dir` before announcing.
     2. Call `Sequencer::promote(last_state, self.node_id, next_epoch)` (which
        sets `lifecycle = Live`) and announce `<show>/ctl/state` via
        `RouteOptions::with_identity(state_id, next_epoch)` plus
        `<show>/ctl/leader/<self.node_id>/e<next_epoch>` across all configured
        relays (opening `<show>/ctl/ops/*/e<next_epoch>`).
     3. Switch `program_scene` to `failover_scene` if set, else `Collection::safe()`
        (keeping the active scene only if the show defines neither). Preserve
        every source's `audio` (`muted`, `gain`, `pan`, `delay`), `video`
        (`crop`, `filters`), and `Media` (`looping`, `restart`) verbatim from
        `last_state`—never unmuting a guest muted by the host or by Panic.
     4. Never open local capture devices or `Browser` sources owned by another
        node (`owner != self.node_id`); open only remote `Source::Broadcast`
        feeds and verified `--assets` files present in the target scene.
     5. Instantiate `wgpu` + encoders, adopt `last_state.clock_origin` via
        `moq_mux::catalog::Config::default().with_catalog(seeded)`, floor the
        first catalog timestamp strictly past `last_seen_catalog_ts + 1`, and
        start program media PTS strictly above
        `max(adopted_clock.now() + delta, last_observed_program_pts + frame_period)`
        (absorbing multi-second host clock skew without backward PTS jumps or
        viewer stalls). Open per-epoch media tracks (`v-e{next_epoch}.*`,
        `a-e{next_epoch}.*`) and announce `<show>/program` across all relays via
        `RouteOptions::with_identity(program_id, next_epoch)` starting with an
        immediate IDR keyframe.

3. **Split-brain fencing on Primary recovery**:
   - Whenever any active compositor observes a peer route on `<show>/ctl/state`
     carrying `epoch > self.epoch` (or equal `epoch` with deterministic
     `leader` ID tie-break):
     - It immediately stops sequencing, withdraws its `<show>/program` and
       `<show>/ctl/state` routes, closes its encoders, and enters `Follower`
       mode synchronized to the winning `<show>/ctl/state`.

4. **Quiesced zero-gap planned handoff (`BeginHandoff` / `HandoffReady`)**:
   - Preflight check: before initiating handoff to `target`, inspect the active
     scene for sources with `owner != target` (host-local captures or browsers
     that `target` cannot and will not open). Either cut to `safe` /
     `failover_scene` automatically when switching away from the owning host,
     or require explicit `--force` confirmation acknowledging those local-only
     layers will be hidden on `target`.
   - 4-step quiesced cutover (preventing silently undone edits and clock jumps):
     1. Active writes `handoff = Preparing { target }` into `<show>/ctl/state`.
     2. `target` verifies required `--assets`, spins up decoders, `wgpu`, and
        encoders off-air (holding its `<show>/program` route
        `RouteOptions::hidden()`), aligns its media PTS offset against the live
        program, and sends `ShowOp::HandoffReady { epoch }` on
        `<show>/ctl/ops/<target>/e<epoch>`.
     3. On receiving `HandoffReady`, Active **stops accepting further mutating
        ops** (returning a retryable `HandoffInProgress` error), records its
        final `last_catalog_ts` and `last_program_pts`, and publishes a terminal
        snapshot `handoff = Frozen { target, final_seq }`.
     4. `target` waits until it observes `state.seq == final_seq` and
        `handoff == Frozen`, then promotes strictly from that snapshot at
        `epoch + 1`: announces `<show>/ctl/state`,
        `<show>/ctl/leader/<self.node_id>/e<epoch+1>`, and `<show>/program`
        (`with_identity(..., epoch + 1)` + fresh per-epoch tracks + immediate
        IDR keyframe at PTS strictly past `last_program_pts`) on the next GOP
        boundary across all relays. Former Active drains its final group,
        withdraws its old-epoch routes (including its old leader route), and
        returns to zero-GPU warm-standby watcher mode. If `target` fails to
        promote within a bounded timeout (e.g. `5s`), Active cancels `handoff`
        and resumes accepting ops.

5. **Verification**:
   - Deterministic `kio::clock::Manual` + local `moq-relay` integration tests:
     - **Idle zero-cost**: Standby connected beside healthy Primary holds zero
       open video encoders/decoders.
     - **Version, tokenless, & public-publish relay refusal**: Standby refuses
       a default `moq-lite-06` relay, a tokenless/public relay, and a relay
       configured with `--auth-public-publish` covering `<show>/ctl/` loudly.
     - **Pre-live and clean-stop do not promote**: (a) connect Standby while
       Primary is off-air (`lifecycle == Offline`, before first Go live) —
       assert Standby stays disarmed past the failover threshold and never puts
       the show on air early; (b) Primary goes live (`lifecycle == Live`,
       program flowing so Standby arms), then stops cleanly via `SIGTERM` /
       host-local `end_show` (publishing `lifecycle = Offline` before
       withdrawing) — assert Standby disarms and never puts the show back on
       air.
     - **Crash failover + wedged Primary fencing**: simulate both abrupt
       Primary disconnect and a wedged Primary whose relay session stays up
       while media stalls; assert Standby promotes at `epoch + 1`, switches to
       `safe = true` scene (rendering a pre-synced looping `brb.mp4` / `brb.png`
       from `--assets` alongside a live remote guest with source filters intact),
       and a plain `hang` viewer on `<show>/program` switches cleanly onto the
       new epoch's tracks without disconnecting or returning to the wedged
       Primary.
     - **Muted guest & Panic preserved**: mute a guest (and separately run
       `ctl panic` against a promoted Standby with a guest under `guest_rooms`);
       assert muted guests stay muted across failover and `ctl panic` mutes
       remote guests on the promoted Standby.
     - **Host clock skew**: run Primary and Standby with ±3 s wall-clock skew;
       assert crash failover and planned handoff advance media PTS monotonically
       with zero backward jump and zero 3-second stall.
     - **Standby-side partition, relay restart, & 2-relay failover**: (a) sever
       Standby's link for >`1500ms` and separately restart the relay while
       Primary stays healthy — assert Standby does NOT depose Primary; (b) run
       Primary + Standby across two relays and drop Primary's link to relay 1
       only — assert Standby sees `<show>/program` live on relay 2 and does NOT
       promote.
     - **Split-brain fence**: reconnect a partitioned old Primary after Standby
       processes a post-failover `Cut` op; assert old Primary yields to
       `Follower` and Standby's scene stays on air.
     - **No unauthorized device open on handoff**: hand off a show containing a
       host-owned `Camera { id: None }` / `Microphone { id: None }` to a second
       compositor; assert the second compositor refuses to open its own default
       camera/mic.
     - **Quiesced planned handoff & reclaim**: inject a `Cut` op immediately
       before `HandoffReady` and another after `Frozen`; assert the first cut
       lands in `final_seq` and survives on Target while the second is cleanly
       rejected, then reclaim back to Primary cleanly.
     - **Asset readiness failure**: remove or alter a safe-scene asset in
       `--assets`; assert Standby reports not-ready and refuses `HandoffReady`.

Validation: `just ci` passes.

## Required

- [Extract UI-free rs/moq-compositor crate, headless binary, and semantic ctl CLI](/quest/m2/moq-compositor-crate.md) - provides the headless `moq-compositor` runtime, deterministic show identities, persisted `node_id`/epoch, and UTC `<show>/program` publishing pipeline
