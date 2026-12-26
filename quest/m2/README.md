# m2: network-native studio

## Goal

Decouple `moq-scene` into a network-native MoQ show namespace—authoritative show
state and semantic ops over `moq-json`, a UI-free `rs/moq-compositor` crate and
headless binary with warm-standby priority failover on a shared UTC clock, and
desktop `moq-studio` adoption—so multiplayer production, remote/AI switching,
and zero-drop Local GPU ↔ Cloud/Edge compositor handoff work without re-bloating
the lean `m0` desktop app.

Non-goals: changing `m0` or `m1` desktop scope, resurrecting deleted local-GPU
replay/markers or desktop phone-remote room channels, persisting wire IDs into
`show.toml`, or adding upstream `moq` library changes in this repository.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` after clean-room redraw):

- ✅ Revive `m2` for the core network-native foundation (`Show State over moq-json + Semantic Ops`, UI-free `rs/moq-compositor` + warm-standby priority failover, and desktop `moq-studio` adoption), keeping `m0` lean and shipping after `m1`'s actor and clock foundations (rejected: cherry-picking extra moonshot bets into `m2` now; stopping `m2` at a headless-only spike without wiring `moq-studio`; dropping).
- ✅ Keep wire-only stable IDs on `<show>/state` and `<show>/ops` while keeping `show.toml` human-readable and name-keyed (rejected: persisting stable IDs in `show.toml` v2; keeping positional arrays on the wire).
- ✅ Embed the Show Sequencer inside whichever compositor holds active priority, with monotonic fencing epochs so a returning partitioned Primary yields automatically to follower mode instead of clobbering Standby edits; a standalone sequencer daemon remains optional later (rejected: requiring a standalone server for solo/two-node failover; desktop-only read-only failover; strict priority preemption).
- ✅ Put the UI-free headless engine and binary in a dedicated workspace crate `rs/moq-compositor` (zero `egui`/`eframe`/`winit` dependencies) that `moq-studio` also adopts as its shared core (rejected: adding a second `[[bin]]` inside `rs/moq-scene`; adding a mode flag inside `rs/moq-studio`).
- ✅ Run standby compositors as zero-idle-GPU warm-standby CPU watchers that spin up on Primary crash or pre-warm on planned handoff, automatically switching to the show's `safe = true` scene (with optional `failover_scene` override) on crash promotion so remote MoQ guests stay live (rejected: continuous hot-standby dual GPU rendering; leaving vanished local layers blank on the active scene).
- ✅ Keep `moq-studio --control` (AccessKit) for GUI/E2E testing and introduce the typed MoQ ops CLI (`moq-compositor ctl`) alongside it (rejected: replacing `moq-studio ctl` immediately).

### Namespace layout

Every show on a relay is a scoped MoQ prefix `<show>/`:

- `<show>/state` (`moq-json::snapshot`): authoritative `ShowState` (fencing
  `epoch`, monotonic `seq`, ID-keyed scenes/items/sources/audio, active
  `program_scene`, transition UTC start timestamp, and typed reactive `vars`),
  announced with `RouteOptions::with_identity(state_id, epoch)` so the highest
  `epoch` wins at the relay unconditionally.
- `<show>/ops/<actor>` (`moq-json::stream`): lossless ordered semantic commands
  from authorized producers, CLIs, or AI agents, scoped by `moq-auth` publish
  prefixes.
- `<show>/in/<node>/<source>` (standard `hang` broadcasts): remote guests and
  decoupled capture feeds on UTC-mapped `moq_mux::Clock`.
- `<show>/program` (standard `hang` broadcast): composited program video and
  audio published with a fresh `moq_net::Identity` per active turn (cost `0`
  while active; higher cost via `RouteOptions::with_cost` during pre-warm), on
  one shared UTC `moq_mux::Clock`, so `moq_mux::follow::Identities` switches
  viewers cleanly across handoffs and failovers without splicing incompatible
  encoder tracks.

## Related

- [m1: after the studio ships](/quest/m1/README.md) - prerequisite actor and runtime perf foundations
- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - slims the desktop core before m2 builds the network-native layer
- [Pin current moq](/quest/m0/pin-moq.md) - brings current `moq-json`, `moq-mux::Clock`, `moq-auth::lease`, and `moq-net` priority/standby into the workspace
