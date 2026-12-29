# [S] Decouple show CAS revision from operational status and fix 60 ms JS re-renders

## Goal

Stop asynchronous destination, guest, and recording status updates from bumping
the `?expected_revision=` compare-and-set revision or resending full
`collection` snapshots over `/api/v1/ws`, eliminate unnecessary 60 ms reactive
re-renders in `js/studio`, fix the latent `SceneId(0)` falsy bug, and normalize
missing-target HTTP `404` responses.

Non-goals: replacing HTTP REST or changing the bidirectional WS command/ack
framing landed in `#613`.

## Plan

Decisions settled 2026-12-29 (24-hour PR audit `/quest-plan`):

- **Revision & WS split:** ✅ decouple durable show CAS revision from
  operational status so `destinations`, `guests`, and `recording` updates push
  over WebSocket without bumping `?expected_revision=` or resending
  `collection` (rejected: keeping them inside `ShowState` with full-collection
  resends; leaving the combined revision unchanged).

Implementation steps:

1. **Decouple show CAS revision from operational status (`rs/moq-studio/src/engine.rs`, `api.rs`, `doc/api.md`)**:
   - Keep `ShowState.revision` (`doc.revision`) advancing **only** on durable
     show/stage edits (`Edit`, `Undo`, `Redo`, `Take`, `Cut`, `SetOffAir`,
     `Panic`, and guest room mutations that modify `Collection`), and stop
     calling `changed()` / bumping `doc.revision` on `Command::Play`/`Stop`,
     `EndStream`, `StartRecording`/`StopRecording`, or async `guests`/
     `destinations`/`recording` status transitions (`rs/moq-studio/src/engine.rs:1768,1945,1949,1977,2286-2291`).
   - Publish operational state (`ops_revision: u64`, `guests`, `destinations`,
     `recording`) through a dedicated `watch::Receiver<Arc<OpsState>>` (exact
     same reliable-latest pattern as `ShowState`), so slow WebSocket clients
     never drop an operational status transition on a skipped 60 ms telemetry
     tick. Send a dedicated `"type": "ops"` message whenever `ops_revision`
     advances beyond what that socket last sent, include `ops_revision` in
     `GET /api/v1/state`, `"type": "state"`, and WS `"ack"` responses, and
     keep `GET /api/v1/state` and initial `"type": "state"` carrying the full
     combined snapshot.
   - Verify `?expected_revision=N` on HTTP and WS edits no longer returns
     `409 Conflict` when an unrelated RTMP destination retries or a guest
     renews, and that RTMP retries do not re-serialize or transmit `collection`.
2. **Preserve ordering, eliminate 60 ms reactive churn, and fix `SceneId(0)` in `js/studio` (`js/studio/src/producer/state.ts`, `api.ts`, `add.ts`, `fake.ts`)**:
   - Update `reduce()` (`js/studio/src/producer/state.ts:234-245`) to compare
     `revision` for durable show fields (`collection`, `program_scene`,
     `off_air_scene`, `undo`, `redo`) and `ops_revision` independently for
     operational fields (`guests`, `destinations`, `recording`) so an older HTTP
     reply captured at the same `revision` can never overwrite newer
     `destinations`/`guests`/`recording` state delivered over WebSocket. Update
     `#settleAcks()` (`js/studio/src/api.ts:393`) to settle against both
     `revision` and `ops_revision` when present.
   - In `reduce()` and `Mixer.#publish()` (`js/studio/src/api.ts:435-443`),
     preserve object identity (`model.conditions`, `model.health`, and overlaid
     `Show`) when contents are structurally equal so subscribed effects do not
     re-run at 16.7 Hz during idle ticks or pointer drags.
   - Fix `!show?.off_air_scene` in `js/studio/src/producer/add.ts:205` to
     `show?.off_air_scene == null`, start `SceneId::fresh()` / `Id::fresh()` at
     `1` (matching `Collection::next_version` and `fake.ts`, or cover ID `0` in
     `fake.ts` tests as well).
3. **Normalize missing-target `404`s and prune dead result variant (`rs/moq-studio/src/engine/edit.rs`, `engine.rs`, `api.rs`)**:
   - Return `Rejected::Missing` (`404 Not Found`) for `DELETE /api/v1/sources/{missing}`,
     `PATCH /api/v1/audio/{missing}`, and `POST /api/v1/sources/{missing}/play|stop`
     when the named source does not exist (matching scenes, items, guests, and
     destinations).
   - Remove the never-constructed `CommandResult::Message` variant
     (`rs/moq-studio/src/engine.rs:238,517`, `rs/moq-studio/src/api.rs:1677`).

Validation: Rust API/WS tests verifying destination retries, guest renewals, and `Play`/`Stop`/recording transitions advance `ops_revision` without bumping `revision`, triggering `409 Conflict`, or resending `collection` on WS, slow WS clients still receive the latest `"ops"` state, and missing source/audio routes return `404`; JS unit tests verifying stale HTTP replies at the same `revision` with an older `ops_revision` cannot regress newer WS operational state, `#settleAcks()` respects `ops_revision`, `conditions`/`health`/`show` signal stability across identical 60 ms ticks, and `off_air_scene === 0` handling; `just ci` and `just render-sw` pass.
