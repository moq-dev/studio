# [M] Show wire protocol and embedded sequencer

## Goal

`moq-scene` defines the UI-free MoQ Show protocol (`ShowState`, `ShowOp`,
`OpResult`, and `Sequencer`): live show state (scenes, layers, sources, audio
settings, active `program_scene`, active transition with its UTC start
timestamp, and typed `vars`) is keyed by wire-only stable IDs and published over
`moq-json::snapshot` (`<show>/state`), while authorized peers submit semantic
commands over `moq-json::stream` (`<show>/ops/<actor>`). An embedded single-writer
`Sequencer` validates every op against `Collection::validate` and role policy,
stamps monotonic `(epoch, seq)` fencing metadata, emits RFC 7396 merge-patch
deltas, and imports/exports human-readable name-keyed `show.toml` without adding
persisted IDs to the file format.

Non-goals: persisting wire IDs into `show.toml` (schema v2), running a
standalone sequencer daemon or Durable Object, modifying `moq-studio`'s UI, or
adding upstream `moq-json` wire changes.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan`):

- ✅ Use wire-only stable IDs (e.g., ULID/UUID or stable string IDs mapped to
  `SceneId` / `Item::id`) on `<show>/state` and `<show>/ops`, keeping `show.toml`
  human-readable and name-keyed (rejected: persisting IDs in `show.toml` v2;
  using positional JSON arrays on the wire, which RFC 7396 replaces whole on
  every layer edit and breaks concurrent edits).
- ✅ Embed the `Sequencer` inside whichever compositor holds active priority,
  with monotonic fencing `epoch` so Standby promotion cleanly fences a
  partitioned Primary without requiring an external coordinator (rejected:
  requiring a standalone sequencer server; desktop-only read-only failover).

### Protocol design

1. **Wire document (`ShowState`) in `rs/moq-scene/src/protocol.rs`**:
   - Re-add `moq-json` (workspace path dep with `async`) and `serde_json` to
     `rs/moq-scene/Cargo.toml` once `drop-compose-and-published` has removed
     `composition.rs`.
   - Mirror the post-`m0` lean `Collection` schema (after
     [Prune Studio to a lean m0](/quest/m0/prune/README.md) and
     [Audio is layers](/quest/m0/ux/audio-layers.md), without re-introducing
     pruned fields such as `audio_scenes`, `published`, `slots`, or `keep_clear`).
   - Versioned schema (`version = 1`), serialized over `moq-json::snapshot`
     (with `Refresh` rollover so late-joining directors and standbys receive a
     clean snapshot immediately). Announce `<show>/state` using
     `moq_net::origin::RouteOptions::with_identity(state_id, epoch)` (where
     `moq-net` ensures the highest `epoch` wins over any stale older route) and
     monotonically increasing unscaled group keys across epochs (e.g., packing
     `(epoch, seq)` strictly upward and opening each new epoch with a full
     snapshot group so `moq-net` never splices colliding keys).
   - Top-level fields: `version`, `epoch: u64` (fencing generation), `seq: u64`
     (monotonic per-epoch op counter), `leader: String` (active compositor node
     identity), `canvas`, `portrait`, `transition`, `sources` (map by source
     name), `scenes` (`BTreeMap<WireId, WireScene>` plus `scene_order: Vec<WireId>`),
     `top` (`BTreeMap<WireId, WireItem>` plus `top_order: Vec<WireId>`),
     `program_scene: Option<WireId>`, `active_transition: Option<LiveTransition>`
     (carrying `from`, `to`, `kind`, `started_wall_us` on UTC `moq_mux::Clock`),
     `failover_scene: Option<WireId>`, and `vars: BTreeMap<String, serde_json::Value>`.
   - Keying scenes and items in maps (with small sibling order vectors) lets RFC
     7396 merge-patch send only the single changed layer field (e.g. a layer
     rect or gain edit) while two producers edit different layers in the same
     scene concurrently without positional-index collisions.
   - Bidirectional conversion `ShowState::from_collection(&Collection, ...)` and
     `ShowState::to_collection() -> Result<Collection, Error>`, preserving
     name-keyed `show.toml` serialization and using `Collection::recognize` when
     importing external `show.toml` edits onto existing wire IDs.

2. **Typed semantic commands (`ShowOp`) on `<show>/ops/<actor>`**:
   - Each actor publishes a `moq-json::stream` track of `Envelope { id, base_epoch, op }`:
     - Switching: `Cut { scene }`, `Transition { scene, transition }`, `Panic`.
     - Scene/layer/source mutations: `PatchScene`, `ReorderScenes`, `AddItem`,
       `PatchItem`, `RemoveItem`, `ReorderItems`, `SetSource`, `RemoveSource`,
       `SetAudio`, `SetVideo`, `SetCanvas`, `SetTransition`.
     - Reactive data & orchestration: `SetVar { key, value }`,
       `ApplyCollection { toml }` (structural diff by name/recognize), and
       `Handoff { target_leader }`.
   - Each op rejects loudly if `base_epoch` is older than the sequencer's current
     `epoch` (stale client fencing) or if applying it fails `Collection::validate`.

3. **Embedded `Sequencer` & role enforcement**:
   - Owns the current `ShowState` and `moq_json::snapshot::Producer` for
     `<show>/state`, plus an optional per-actor ack/status map in `ShowState`
     (bounded to the latest processed op ID and error per actor, preventing
     unbounded state growth).
   - Enforces a configurable `RolePolicy` per actor path (e.g., `Director` full
     access; `Audio` restricted to `SetAudio`; `Graphics`/`Agent` restricted to
     `SetVar` and off-air scene mutations, structurally blocked from unmuting
     muted mics or overriding Panic).
   - Supports `Sequencer::promote(last_state, new_leader)` to bump `epoch += 1`
     and resume sequencing cleanly from any subscriber's last `<show>/state`
     snapshot during Standby failover.
   - Never blocks or depends on `egui`, `winit`, or `moq-tokio` (works over
     abstract `moq-net` origins/tracks so both in-process tests and `moq-relay`
     sessions use the exact same implementation).

4. **Verification**:
   - Unit tests for `ShowState` ↔ `Collection` round-trips, `show.toml`
     compatibility (zero IDs written to TOML), role policy denials, and stale
     `base_epoch` fencing.
   - Integration test over an in-memory `moq-net` origin / local `moq-relay`
     proving: (a) two concurrent producers editing distinct layers in one scene
     converge cleanly via RFC 7396 merge patches; (b) a late joiner hydrates
     current `ShowState` from `<show>/state`; (c) `Sequencer::promote` bumps
     `epoch` and rejects ops stamped with the old `epoch`.

Validation: `just ci` passes.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings current `moq-json` (`snapshot` RFC 7396 merge-patch + `stream` lossless log) into the workspace
- [Add runtime SceneId and migrate UI Picked selection to Id](/quest/m0/dev-quality/scene-id-and-picked.md) - provides runtime `SceneId` and `Item::id` identities that wire IDs map onto

## Related

- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - settles the lean `Collection` fields mirrored by `ShowState`
- [Audio is layers](/quest/m0/ux/audio-layers.md) - unifies audio routing into layers before `ShowState` freezes its wire fields
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - desktop actor command boundary aligns with `ShowOp`
- [Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md) - provides the shared UTC timeline for `started_wall_us`
