# [M] Split show state from telemetry and move edits inside the actor by stable ID

## Goal

Eliminate 60 Hz full-`Collection` cloning and WebSocket serialization churn,
eliminate TOCTOU edit conflicts between concurrent HTTP/WS/actor operations,
and replace positional-index undo/redo workarounds (`align_history_audio`,
`without_guest` history tripling) with ID-addressed edits evaluated inside the
program actor.

Non-goals: changing the external HTTP route table or adding bidirectional WS
command dispatch (built on top in
[control-api-ws-rpc-and-errors](/quest/m0/control-api-ws-rpc-and-errors.md)),
or restructuring `LiveState` / relay / encoder lifecycle state machines
(owned by [live-controller-state-machine](/quest/m0/live-controller-state-machine.md)).

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **Scope & milestone:** ✅ land state/telemetry splitting and actor-owned
  ID-addressed edits in `m0` ahead of shipping the headless control API
  (rejected: shipping `m0` with TOCTOU REST drafts and 60 Hz full-collection
  clones and fixing them in `m1`).

Implementation steps:

1. **Split immutable `ShowState` from `TelemetrySnapshot` (`rs/moq-studio/src/engine.rs`, `api.rs`)**:
   - Separate `StateSnapshot` into:
     - `Arc<ShowState>`: `revision`, `collection: Arc<Collection>`,
       `program_scene`, `off_air_scene`, `undo`, `redo`, `guests`,
       `destinations`, `recording`. Published on its own `watch::Sender`
       **only when `revision` increments**—never from `Program::frame()`'s
       30–60 Hz render loop.
     - `Arc<TelemetrySnapshot>` (or plain `TelemetrySnapshot`): `revision`,
       `sources` runtime status (including proactively populated picture
       `size`), `peak_audio_levels`, `health`, `live`, `video_pts`,
       `audio_pts`. Published at ~15–20 Hz (matching WebSocket `tick` cadence)
       or on `live`/source-status change, never cloning `Collection`.
   - Update `ws_handler` (`rs/moq-studio/src/api.rs`) to select directly on
     `show.changed()` (emitting `type: "state"` only when `ShowState` changes)
     and `telemetry` ticks (emitting `type: "tick"` without constructing
     `ApiCollection`).
2. **Address `moq_scene::Change` by stable ID and decouple live `heard` routing (`rs/moq-scene/src/edit.rs`, `rs/moq-studio/src/engine.rs`, `engine/guests.rs`)**:
   - Change `Change::Scene` and `Change::Item` to address targets by `SceneId`
     and `Id` (with explicit move/reorder representation rather than fragile
     positional `usize` splice indices and whole-struct equality checks).
   - Separate ephemeral live program routing (`heard`) from persistent show
     `Audio` settings in `History` (e.g., track live-routed sources in the
     engine or apply automatic `Take`/`Cut` hearing outside `History` without
     breaking prior undo steps), deleting `align_history_audio` and
     `restore_history_audio` (`engine.rs:956-1019`).
   - Simplify `without_guest` (`engine/guests.rs:185-234`) so revoking a guest
     filters/strips guest placements by source name/ID cleanly without
     replaying and tripling every historical edit's `changes`.
3. **Evaluate mutations inside the program actor (`rs/moq-studio/src/engine.rs`, `api.rs`)**:
   - Replace pre-built `Command::ApplyEdit(Edit, Option<u64>)` from stale
     `engine.snapshot()` reads in `api.rs` with typed actor-evaluated commands
     (`CreateScene`, `PatchScene`, `DeleteScene`, `AddItem`, `PatchItem`,
     `DeleteItem`, `PutSource`, `DeleteSource`, `PatchAudio`, `PatchShow`,
     etc.) that build and commit `Draft`s atomically against the actor's live
     `self.collection`.
   - Preserve optional optimistic concurrency (`expected_revision`) if callers
     want strict CAS, while eliminating spurious conflicts between independent
     concurrent edits (e.g., dragging item A while guest B arrives or scene C
     is renamed).
4. **Fix actor task retention and proactive source dimensions (`rs/moq-studio/src/engine.rs`, `rs/moq-scene/src/source.rs`)**:
   - Replace `source_tasks: Vec<tokio::task::JoinHandle<()>>` with a
     `tokio::task::JoinSet<()>` drained periodically so finished image/removed
     source tasks never accumulate indefinitely.
   - Surface known picture dimensions (`feed.picture_size()` /
     `compositor.picture_size()`) in `TelemetrySnapshot` as soon as a source
     decodes its first frame or image, without requiring a thumbnail fetch.
5. **Tests**:
   - Verify `Program::frame()` performs zero `Collection` clones and does not
     wake `ShowState` watchers on steady-state ticks.
   - Verify concurrent edits on distinct items/scenes and interleaved
     `Take`/guest events succeed without spurious `Conflict` errors, and that
     undo/redo across `Take` and guest revocation remains valid and atomic.

Validation: `just ci` and `just render-sw` pass.

## Related

- [control-api-ws-rpc-and-errors](/quest/m0/control-api-ws-rpc-and-errors.md) - builds bidirectional WS commands, structured errors, and compound endpoints on top of actor-evaluated commands
- [live-controller-state-machine](/quest/m0/live-controller-state-machine.md) - independently decomposes `Program`'s relay/video/live lifecycle
