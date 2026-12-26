# [M] Show wire protocol and embedded sequencer

## Goal

`moq-scene` defines the UI-free MoQ Show protocol (`ShowState`, `ShowOp`,
`WireSource`, and `Sequencer`): live show state mirroring the complete post-`m0`
lean `Collection` (sources, `audio` settings, `video` crops/filters, scenes,
layers, active `program_scene`, active transition with its UTC start timestamp,
`lifecycle`, `guest_rooms`, shared program `clock_origin`/PTS floors, and
handoff state) is keyed by wire-only stable IDs and published over
`moq-json::snapshot` under an operator-scoped prefix (`<show>/ctl/state`), while
authorized operators submit semantic commands over per-epoch `moq-json::window`
tracks (`<show>/ctl/ops/<actor>/e<epoch>`). An embedded single-writer
`Sequencer` enforces monotonic `(epoch, seq)` fencing, separates in-process
host ops from MoQ-received remote ops so remote peers can never spoof the host
or open undeclared local captures/files/browser URLs, redacts private device
IDs, host paths, and browser URLs while keeping all non-private source fields,
and round-trips losslessly to human-readable name-keyed `show.toml`.

Non-goals: persisting wire IDs into `show.toml` (schema v2), reactive `vars` /
`SetVar` (deferred until a layer consumes them), per-actor `RolePolicy` tables
(deferred until a second operator role has a consumer), per-source "remote may
show" flags, running a standalone sequencer daemon, modifying `moq-studio`'s UI,
or adding upstream `moq-json` wire changes.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` and `/quest-review`):

- ✅ Use wire-only stable IDs (mapped to runtime `SceneId` / `Item::id`) on
  `<show>/ctl/state` and `<show>/ctl/ops/*`, keeping `show.toml` human-readable
  and name-keyed (rejected: persisting IDs in `show.toml` v2; using positional
  JSON arrays on the wire, which RFC 7396 replaces whole on every layer edit).
- ✅ Embed the `Sequencer` inside whichever compositor holds active leader
  status, using deterministic per-show `moq_net::Identity` values (`state_id`,
  `program_id`) with monotonic fencing `epoch` (`RouteOptions::with_identity`)
  over `moq-lite-07` so the relay unconditionally supersedes stale lower epochs
  (rejected: standalone sequencer server; desktop-only read-only failover).
- ✅ Ship one operator trust boundary gated by explicit `moq-auth` tokens
  scoped to `<show>/ctl/` (checked in `moq-compositor` via the relay-returned
  `Grant` and an unauthenticated probe so public-publish relays are refused):
  remote operators may switch and toggle already-declared scenes and sources
  and run `Panic`, while every MoQ-delivered op goes strictly through
  `apply_remote` and is blocked by default from adding or repointing local
  capture, file, or browser sources, and starting/ending the show (`go_live` /
  `end_show`) is a host-local `Sequencer` lifecycle call rather than a wire
  `ShowOp` (rejected: per-actor `RolePolicy` tables before a second role has a
  user; per-source "remote may show" flags adding UI chrome to every source;
  letting remote operators end the show and disarm Standby).
- ✅ Defer `vars` / `ShowOp::SetVar` until a reactive layer consumes them
  (rejected: free-form `serde_json::Value` or typed scalar `vars` in wire v1).

### Protocol design

1. **Deterministic show identities and namespace layout (`rs/moq-scene/src/protocol.rs`)**:
   - Re-add `moq-json` (workspace path dep with `async`) and `serde_json` to
     `rs/moq-scene/Cargo.toml` once `drop-compose-and-published` has removed
     `composition.rs`.
   - Derive deterministic per-show `moq_net::Identity` values (`state_id`,
     `program_id`) from a canonical show identifier (parsed via `Identity`'s
     string constructor, never minted randomly per process) so every compositor
     serving the same show shares one identity namespace and `moq-net`'s
     `Epochs::superseded` compares epochs across nodes and restarts.
   - Define the operator control/state paths (`<show>/ctl/state`,
     `<show>/ctl/leader/<node_id>/e<epoch>`, `<show>/ctl/ops/<actor>/e<epoch>`)
     separate from viewer-readable `<show>/program`. Leave relay credential
     and grant/public-access enforcement in `rs/moq-compositor` so `moq-scene`
     stays transport- and `moq-auth`-free.

2. **Wire document (`ShowState`) and private-field redaction**:
   - Mirror the complete post-`m0` lean `Collection` schema (after
     [Prune Studio to a lean m0](/quest/m0/prune/README.md) and
     [Audio is layers](/quest/m0/ux/audio-layers.md), without re-introducing
     pruned fields such as `audio_scenes`, `published`, `slots`, or `keep_clear`).
   - Versioned schema (`version = 1`), published over `moq-json::snapshot` with
     `Refresh` rollover and `RouteOptions::with_identity(state_id, epoch)`.
     Stamp snapshot groups with strictly monotonic unscaled keys packing
     `(epoch, seq)` (opening every new epoch with a full snapshot group) so
     `moq-net` never splices colliding group keys across epochs or restarts.
   - Top-level fields:
     - `version: u32`, `epoch: u64`, `seq: u64`, `leader: String` (persisted
       unique `NodeId` of the active leader), `lifecycle: Lifecycle` (`Offline`
       or `Live` — starts `Offline` off-air before the first Go live, switches
       to `Live` on a new epoch when going live, and returns to `Offline` on
       clean End stream / shutdown before withdrawing `<show>/program` so
       Standbys never promote off-air or after an intentional stop).
     - `clock_origin: hang::catalog::Clock` (shared UTC wall mapping adopted by
       every epoch's `<show>/program` catalog), `last_catalog_ts: u64`, and
       `last_program_pts: u64` (floors used by a promoted leader to avoid
       catalog key collisions or media PTS backward jumps under host clock skew).
     - `canvas`, `portrait`, `transition`, `guest_rooms: Vec<String>` (room
       path prefixes so `Panic` mutes guest broadcasts on any headless or
       promoted Standby compositor).
     - `sources: BTreeMap<String, WireSource>`,
       `audio: BTreeMap<String, Audio>` (`gain`, `muted`, `pan`, `delay`),
       `video: BTreeMap<String, Video>` (source `crop` and post-prune `filters`).
     - `scenes: BTreeMap<WireId, WireScene>`, `scene_order: Vec<WireId>`,
       `top: BTreeMap<WireId, WireItem>`, `top_order: Vec<WireId>`.
     - `program_scene: Option<WireId>`, `active_transition: Option<LiveTransition>`
       (carrying `from`, `to`, `kind`, `started_wall_us`),
       `failover_scene: Option<WireId>`,
       `handoff: Option<HandoffState>` (`Preparing { target }` or
       `Frozen { target, final_seq }`), and
       `acks: BTreeMap<String, ActorAck>` (bounded to currently open ops tracks:
       the latest processed op `last_id` and optional error per active actor,
       pruned once that actor's ops track closes and the snapshot carrying its
       final ack has been published so ephemeral `ctl-<random>` runs never
       accumulate unbounded entries over an all-day show).
   - **WireSource redaction & non-private field preservation**:
     - Redact *only* private/host-specific fields (OS device IDs, browser URLs,
       and absolute filesystem paths), keeping every behavioral field intact:
       - Capture sources (`Camera`, `Display`, `Window`, `PickedDisplay`,
         `PickedWindow`, `Microphone`, `SystemAudio`): `{ kind, owner: NodeId }`.
       - `Browser`: `{ kind, owner: NodeId, width, height }` (URL redacted).
       - `Image`: `{ kind, owner: NodeId, rel_path, sha256 }` (rejecting
         absolute paths and `..` traversal).
       - `Media`: `{ kind, owner: NodeId, rel_path, sha256, looping, restart }`
         (preserving loop/restart behavior across failover; rejecting absolute
         paths and `..` traversal).
       - `Scene`: `{ kind, scene: WireId }` (referencing nested scenes by
         wire ID so scene renames never break nested scene sources).
       - `Color`, `Text`, `Broadcast`: all public fields serialized directly.
     - Local `Collection` ↔ `ShowState` projection reconciles private host
       fields on the owning node (`owner == self.node_id`) and preserves
       name-keyed `show.toml` serialization via `Collection::recognize`.

3. **Per-epoch `moq-json::window` ops (`<show>/ctl/ops/<actor>/e<epoch>`)**:
   - Operators publish `Envelope { id: u64, base_epoch: u64, op: ShowOp }` onto
     a per-epoch `moq-json::window` track (bounded window with `Refresh`
     rollover and `pop` trimming once `ShowState.acks[actor].last_id >= id`).
   - Client op-ID initialization: every client (including one-shot
     `moq-compositor ctl` runs and reconnecting Follower Studios) reads
     `<show>/ctl/state` first and starts at
     `acks.get(actor).map_or(1, |ack| ack.last_id + 1)` so sequential runs under
     the same actor name are never dropped as duplicates.
   - Scoping ops tracks per epoch prevents old-epoch ops from replaying after a
     restart or promotion, and `moq-json::window` avoids `moq-json::stream`'s
     single-group 32 MiB eviction cap during multi-hour shows.
   - Supported `ShowOp` variants:
     - Switching & safety: `Cut { scene }`, `Transition { scene, transition }`,
       `Panic`.
     - Scene/layer/audio/video mutations: `PatchScene`, `ReorderScenes`,
       `AddItem`, `PatchItem`, `RemoveItem`, `ReorderItems`, `SetAudio`,
       `SetVideo`, `SetCanvas`, `SetTransition`, `SetFailoverScene`.
     - Source & file management: `SetSource`, `RemoveSource`, `ApplyCollection { toml }`.
     - Handoff control: `BeginHandoff { target }`, `HandoffReady { epoch }`,
       `CancelHandoff`.
   - Going live (`go_live`) and ending the broadcast (`end_show`) are host-local
     lifecycle methods on `Sequencer`, not wire `ShowOp` variants, so no remote
     operator can kill a live show or disarm Standby over MoQ.

4. **Embedded `Sequencer`, lifecycle, & spoof-proof host security boundary**:
   - Split local and remote entry points structurally (never trusting a
     publisher-chosen `<actor>` path segment):
     - `Sequencer::apply_local(op)`: in-process host channel only; permitted to
       add/repoint local captures, host file paths, and browser URLs, and
       **always permitted while `lifecycle == Offline`** so the host can edit
       scenes freely before Go live or after End stream.
     - `Sequencer::apply_remote(actor, envelope)`: every op received over MoQ
       `<show>/ctl/ops/<actor>/e<epoch>`, **whatever `<actor>` string it uses**,
       goes through `apply_remote`. Rejects every mutating op while
       `lifecycle == Offline`. By default, `apply_remote` also refuses
       `SetSource` and `ApplyCollection` mutations that add or repoint capture
       (`Camera`, `Display`, `Window`, `Picked*`, `Microphone`, `SystemAudio`),
       file (`Image`, `Media`), or `Browser` sources unless the host explicitly
       opts in (`allow_remote_sources = true`, default `false`).
   - Host-local lifecycle methods:
     - `Sequencer::go_live(next_epoch)`: advances `epoch = next_epoch`
       (strictly greater than current `epoch`), clears stale `handoff` and
       `acks`, and sets `lifecycle = Live` (used on Go live and `moq-compositor
       run` startup, allowing clean End stream → off-air edit → Go live again
       without restarting).
     - `Sequencer::end_show()`: sets `lifecycle = Offline` and clears `handoff`
       so the leader publishes `Offline` before withdrawing `<show>/program`,
       disarming Standbys while keeping `apply_local` open for off-air edits.
   - Trust boundary: authorized operators holding a `<show>/ctl/` token are
     trusted to switch between the show's declared scenes, edit/toggle
     already-declared layers, adjust audio/video settings, run `Panic`, and
     add/remove `Color`, `Text`, `Scene`, and `Broadcast` sources; they cannot
     end the show or inject undeclared host devices/files/URLs.
   - Reject any op whose `base_epoch != current.epoch`, any mutating op
     arriving while `handoff` is `Frozen` (except cancellation/timeout), any
     remote op while `lifecycle == Offline`, any duplicate
     `id <= acks[actor].last_id`, or any mutation failing
     `Collection::validate`. Prune `acks[actor]` once that actor's ops track
     closes after its final ack snapshot has been emitted.
   - `ShowOp::Panic` mutes all microphones and all `Broadcast` sources matching
     `ShowState.guest_rooms`, hides all `top` items, and cuts to
     `Collection::safe()` identically on headless and desktop compositors.
   - Supports `Sequencer::promote(last_state, new_leader, next_epoch)` to bump
     `epoch = next_epoch` (strictly greater than `last_state.epoch`), set
     `lifecycle = Live`, clear stale `handoff` and `acks`, preserve `audio`
     (including every `muted` flag) and `video` settings verbatim, and resume
     on `<show>/ctl/ops/*/e<next_epoch>`.
   - Remains strictly UI-free and transport-agnostic (depends on `moq-net`,
     `moq-json`, `moq-mux`, not `moq-auth`, `egui`, `winit`, or `moq-tokio`).

5. **Verification**:
   - Unit tests for `ShowState` ↔ `Collection` round-trips (including `audio`,
     `video` crop/chroma-key filters, looping/restarting `Media`, `Browser`
     `width`/`height`, nested `Source::Scene` across scene renames, and
     `guest_rooms`), zero wire IDs in `show.toml`, wire redaction (no browser
     URLs, device IDs, or absolute paths on `<show>/ctl/state`), path-traversal
     rejection on `rel_path`, and stale `base_epoch` fencing.
   - Lifecycle tests proving: `Sequencer` starts `Offline` with `apply_local`
     succeeding and `apply_remote` rejected; `go_live(1)` enables remote ops;
     `end_show()` returns to `Offline`, rejects further `apply_remote` ops,
     continues accepting `apply_local` off-air edits, and a second
     `go_live(2)` returns to `Live` on epoch 2 cleanly.
   - Security tests proving a remote peer publishing `SetSource { kind = Display }`,
     absolute file paths, or localhost `Browser` URLs onto
     `<show>/ctl/ops/<exact_leader_node_id>/e<epoch>` (spoofing the host's actor
     name) is refused by `apply_remote`.
   - Integration tests over in-memory `moq-net` / local `moq-relay` proving:
     (a) two concurrent operators editing distinct layers in one scene converge
     via RFC 7396 merge patches; (b) sequential one-shot client ops resuming
     from `acks[actor].last_id + 1` (both before and after closed-track `acks`
     pruning) all execute, and `ShowState.acks` shrinks back to empty once
     one-shot ops tracks close; (c) pushing past `moq-json::window` rollover
     and trim produces zero `Evicted` errors and zero duplicate replay on a
     promoted sequencer; (d) `Sequencer::promote` sets `lifecycle = Live`,
     rejects ops from old-epoch tracks, and `Panic` mutes `guest_rooms`
     broadcasts.

Validation: `just ci` passes.

## Required

- [Pin current moq](/quest/m0/pin-moq.md) - brings current `moq-json` (`snapshot` + `window`) and `moq-net` epoch identity routing into the workspace
- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - settles the lean `Collection` schema and completes `drop-compose-and-published` before `protocol.rs` freezes wire version 1
- [Audio is layers](/quest/m0/ux/audio-layers.md) - replaces `audio_scenes` with audio layers before `ShowState` mirrors `Collection`
- [Add runtime SceneId and migrate UI Picked selection to Id](/quest/m0/dev-quality/scene-id-and-picked.md) - provides runtime `SceneId` and `Item::id` identities that wire IDs map onto

## Related

- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - desktop actor command boundary aligns with `ShowOp`
- [Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md) - provides the shared UTC timeline for `clock_origin` and `started_wall_us`
