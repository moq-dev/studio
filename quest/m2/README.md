# m2: network-native studio

## Goal

Decouple `moq-scene` into a network-native MoQ show namespace—authoritative show
state and semantic ops over `moq-json`, a UI-free `rs/moq-compositor` crate and
headless binary with warm-standby failover on a shared UTC clock, and desktop
`moq-studio` adoption—so multiplayer production, remote/AI switching, and
zero-drop Local GPU ↔ Cloud/Edge compositor failover work without re-bloating
the lean `m0` desktop app.

Non-goals: changing `m0` or `m1` desktop scope, resurrecting deleted local-GPU
replay/markers, per-source local capture publishing, or desktop phone-remote
room channels, persisting wire IDs into `show.toml`, adding reactive overlay
`vars` before a layer consumes them, transferring RTMP/WHIP stream keys or
guest room signing keys (`room.jwk`) to a cloud host (hosted egress and hosted
room auth/mix-minus stay outside this milestone), or adding upstream `moq`
library changes in this repository.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` and `/quest-review`):

- ✅ Revive `m2` for the core network-native foundation (`ShowState` + semantic
  ops over `moq-json`, UI-free `rs/moq-compositor` + warm-standby failover, and
  desktop `moq-studio` adoption), keeping `m0` lean and gating on `m0`/`m1`
  foundations (rejected: cherry-picking extra moonshot bets now; stopping `m2`
  at a headless-only spike without wiring `moq-studio`; dropping).
- ✅ Keep wire-only stable IDs on `<show>/ctl/state` and `<show>/ctl/ops/*`
  while keeping `show.toml` human-readable and name-keyed (rejected: persisting
  stable IDs in `show.toml` v2; keeping positional arrays on the wire).
- ✅ Embed the Show Sequencer inside whichever compositor holds active leader
  status, requiring `moq-lite-07` on all compositor/control/cluster links and
  using deterministic per-show `moq_net::Identity` values (`state_id`,
  `program_id`) with monotonic fencing `epoch` (`RouteOptions::with_identity`)
  so the relay unconditionally fences stale lower-epoch `<show>/ctl/state` and
  `<show>/program` routes across clusters and a returning partitioned Primary
  yields automatically to follower mode (rejected: requiring a standalone
  sequencer server; desktop-only read-only failover; strict priority preemption;
  cost-only program ranking; `<show>/program/<epoch>` viewer paths).
- ✅ Ship a single operator trust tier gated by explicit `moq-auth` tokens
  scoped to `<show>/ctl/` (verifying the relay-returned `Grant` and refusing
  relays where an unauthenticated probe can access `<show>/ctl/`): remote
  operators may switch/show already-declared scenes and sources and run `Panic`,
  while all MoQ-delivered ops go through `apply_remote` which refuses adding or
  repointing host capture, file, or browser sources, and starting/ending the
  broadcast (`go_live` / `end_show`) is strictly host-local (rejected:
  per-actor `RolePolicy` tables before a second role has a consumer; per-source
  "remote may show" flags that add inspector chrome to every capture; letting
  remote operators end the show and disarm Standby).
- ✅ Defer reactive `vars` and `ShowOp::SetVar` until a layer or overlay
  consumes them (rejected: adding untyped `serde_json::Value` or typed scalar
  `vars` to wire v1 with no consumer).
- ✅ Put the UI-free headless engine and binary in a dedicated workspace crate
  `rs/moq-compositor` (zero `egui`/`eframe`/`winit` dependencies) that
  `moq-studio` also adopts as its shared core (rejected: adding a second
  `[[bin]]` inside `rs/moq-scene`; adding a mode flag inside `rs/moq-studio`).
- ✅ Run standby compositors as zero-idle-GPU warm-standby CPU watchers that
  spin up on Primary crash or pre-warm on planned handoff, automatically
  switching to `failover_scene` or `Collection::safe()` on crash promotion
  while preserving every source's `muted`/audio settings verbatim, using remote
  MoQ broadcasts and pre-synced `--assets` without reviving per-source local
  capture publishing (rejected: continuous hot-standby dual GPU rendering;
  leaving vanished local layers blank; reviving per-source local capture
  publishing in `m2`).
- ✅ Keep `moq-studio --control` (AccessKit) for GUI/E2E testing and introduce
  the typed MoQ ops CLI (`moq-compositor ctl`) alongside it (rejected:
  replacing `moq-studio ctl` immediately).

### Namespace layout & transport requirements

Every shared show on a relay is a scoped MoQ prefix `<show>/` requiring
`moq-lite-07` (`--listen-version moq-lite-07-wip`, the version carrying route
identities and epochs across the wire) and distinct viewer vs. operator auth
tokens (tokenless/public relays are refused for `<show>/ctl/` and `--standby`):

- `<show>/program` (standard `hang` broadcast; viewer-readable): composited
  program video and audio published under a deterministic per-show `program_id`
  at the active fencing `epoch` (`RouteOptions::with_identity(program_id, epoch)`),
  using per-epoch media track names (`v-e{epoch}.*`, `a-e{epoch}.*`) and one
  shared UTC `moq_mux::Clock` origin adopted via
  `moq_mux::catalog::Config::with_catalog` (with media PTS floored past the
  previous leader's live PTS to absorb host clock skew). Standard `hang`
  viewers stay on one path across failovers and handoffs with zero track
  splicing.
- `<show>/ctl/state` (`moq-json::snapshot`; operator-only read grant):
  authoritative `ShowState` (fencing `epoch`, monotonic `seq`, `leader`,
  `lifecycle` (`Offline | Live`), `clock_origin`, `last_catalog_ts`,
  `last_program_pts`, `guest_rooms`, redacted ID-keyed `sources`, `audio`,
  `video`, `scenes`, `top`, active `program_scene`, transition UTC start
  timestamp, `handoff`, and bounded per-active-actor ack watermarks), announced
  under a deterministic per-show `state_id` at `epoch`
  (`RouteOptions::with_identity(state_id, epoch)`) so the highest `epoch` wins
  unconditionally at the relay.
- `<show>/ctl/leader/<node_id>/e<epoch>` (empty presence route; operator-only
  publish/subscribe grant): lightweight route announced by the active leader
  while live so a restarting node holding its local `node.lock` can recognize
  its own lingering dead session from route announcements alone without
  blocking on a 10 s dead-session subscription.
- `<show>/ctl/ops/<actor>/e<epoch>` (`moq-json::window`; operator-only
  publish/subscribe grant): bounded ordered semantic commands scoped per epoch
  so old-epoch ops never replay and long-running shows roll and trim without
  hitting `moq-json::stream`'s single-group eviction cap.
- Remote MoQ inputs (such as guests in the show's room or external `hang`
  broadcasts): referenced as ordinary `Source::Broadcast` paths on the relay.

## Related

- [m1: after the studio ships](/quest/m1/README.md) - prerequisite actor and runtime perf foundations
- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - slims the desktop core before m2 builds the network-native layer
- [Pin current moq](/quest/m0/pin-moq.md) - brings current `moq-json`, `moq-mux::Clock`, `moq-auth::lease`, and `moq-net` epoch identity routing into the workspace
