# [M] Decouple show CAS revision from ops status, tighten WS/API errors, and clean up JS client

## Goal

Stop asynchronous destination, guest, and recording status updates from bumping
the `?expected_revision=` compare-and-set revision or resending full
`collection` snapshots over `/api/v1/ws`, tighten the pre-1.0 WS command and
error surfaces landed in `#613` (dropping serde aliases, dead `field`,
substring error matching, and silent-ignore regressions), delete the JS
`#rpcPath` URL re-parser and 60 ms reactive re-render churn, fix the latent
`SceneId(0)` falsy bug, and normalize missing-target HTTP `404` responses.

Non-goals: replacing HTTP REST routes or changing the authenticated
`Sec-WebSocket-Protocol` transport landed in `#608`.

## Plan

Decisions settled 2026-12-29 and 2026-12-30 with the maintainer (`/quest-plan`):

- **Revision & WS split:** ✅ decouple durable show CAS revision from
  operational status so `destinations`, `guests`, and `recording` updates push
  over WebSocket without bumping `?expected_revision=` or resending
  `collection` (rejected: keeping them inside `ShowState` with full-collection
  resends; leaving the combined revision unchanged).
- **Pre-1.0 `#613` API/WS tightening:** ✅ drop pre-1.0 serde aliases and dead
  `ApiErrorBody.field`, standardize audio/source WS params on `name`, fail
  closed on invalid WS `id`, mutually-exclusive `add_item`, unsupported
  `expected_revision`, and ignored `?gesture=`, replace string-matching
  `ApiError` classifiers with typed errors, route `duplicate_scene` through
  `Input`, and replace JS `#rpcPath` URL re-parsing with direct typed WS
  command dispatch (rejected: fixing only fail-closed checks while leaving
  aliases/`#rpcPath`; leaving `#613` unchanged).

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
2. **Tighten `#613` WS/HTTP validation, error typing, and missing-target `404`s (`rs/moq-studio/src/api.rs`, `api/guests.rs`, `api/outputs.rs`, `engine/edit.rs`, `engine.rs`, `guests.rs`, `destinations/store.rs`, `record.rs`, `doc/api.md`)**:
   - Delete pre-1.0 `#[serde(alias = ...)]` shims on `WsItemCommand`,
     `WsAudioCommand`, `WsSceneCommand`, `WsDuplicateCommand`, `WsCutCommand`,
     `WsScenePatchCommand`, and `WsAddItemCommand` (`rs/moq-studio/src/api.rs:641-720`).
     Standardize source/audio WS commands (`patch_audio`, `put_source`,
     `delete_source`, `play`, `stop`) on `"name"` (updating `js/studio` and
     `doc/api.md` in lockstep), and reject `add_item` when both `top: true` and
     `scene: Some(_)` are passed instead of silently ignoring `scene`.
   - Fail closed in `ws_dispatch` (`api.rs:734-750`) when `frame.id` exceeds
     128 bytes or contains control characters (return an error ack without
     executing the command instead of mutating with `id: ""`).
   - Stop stripping and ignoring `expected_revision` on `take`, `cut`,
     `off_air`, `undo`, `redo`, `panic`, `play`, `stop`, and `go_live` in
     `ws_command` (`api.rs:774-953`); either reject `expected_revision` on ops
     that do not support conditional revision checks (matching HTTP's
     `deny_unknown_fields` query behavior) or restrict `expected_revision`
     strictly to the conditional edit ops' typed parameter structs.
   - Split `Condition` (`api.rs:1431`) so `?gesture=` is accepted only by
     `PUT /api/v1/sources/{name}` and rejected with `400` on the 11 other HTTP
     edit routes that currently accept and ignore it.
   - Route `POST /api/v1/scenes/{id}/duplicate` (`api.rs:1492-1516`) through
     an optional-JSON extractor built on `Input<DuplicateInput>` so it enforces
     `413 Payload Too Large` and `415 Unsupported Media Type` identically to
     every other JSON control route.
   - Replace substring-matching error classification in
     `ApiError::{guest, destination, domain, recording}` (`api.rs:1788-1840`)
     with typed error enums (extending `Rejected` / typed guest, destination,
     and recording errors so rewording an internal message cannot silently turn
     a `404`/`409` into `500`/`400`), and remove the dead never-populated
     `ApiErrorBody.field` (`api.rs:1745`) and its speculative `doc/api.md` note.
   - Return `Rejected::Missing` (`404 Not Found`) for `DELETE /api/v1/sources/{missing}`,
     `PATCH /api/v1/audio/{missing}`, and `POST /api/v1/sources/{missing}/play|stop`
     when the named source does not exist (matching scenes, items, guests, and
     destinations), and remove the never-constructed `CommandResult::Message`
     variant (`rs/moq-studio/src/engine.rs:238,517`, `rs/moq-studio/src/api.rs:1677`).
3. **Clean up `js/studio` client dispatch, preserve ordering, eliminate 60 ms churn, and fix `SceneId(0)` (`js/studio/src/api.ts`, `producer/state.ts`, `producer/add.ts`, `producer/studio.ts`, `producer/fake.ts`)**:
   - Delete `#rpcPath()` URL-string re-parser (`js/studio/src/api.ts:536-573`,
     including its dead `"panic"` branch) and collapse the 4 copy-pasted
     WS-to-HTTP fallback `try/catch` blocks into one shared helper taking an
     explicit typed `{ op, params }` alongside its HTTP fallback. Keep
     `#lastState` strictly a `State` snapshot (do not overwrite
     `#lastState.type` with `"tick"` at `api.ts:375-378`). In `Studio.create()`
     (`js/studio/src/producer/studio.ts:98-125`), clean up the newly created
     unplaced source if `placeSource()` fails so failed placement does not
     leave an orphan behind.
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
     `show?.off_air_scene == null`, and start `SceneId::fresh()` / `Id::fresh()`
     at `1` (matching `Collection::next_version` and `fake.ts`, while keeping
     ID `0` covered in `add.ts` tests).

Validation: Rust API/WS tests verifying destination retries, guest renewals, and
`Play`/`Stop`/recording transitions advance `ops_revision` without bumping
`revision`, triggering `409 Conflict`, or resending `collection` on WS; slow WS
clients still receive the latest `"ops"` state; full WS op coverage including
rejected aliases, bad WS `id`, mutually-exclusive `add_item`, unsupported
`expected_revision`, rejected `?gesture=` on non-source routes,
`duplicate_scene` `413`/`415` parity, typed `ApiError` responses without
`field`, and `404` on missing source/audio routes; JS unit tests verifying stale
HTTP replies at the same `revision` with an older `ops_revision` cannot regress
newer WS operational state, `#settleAcks()` respects `ops_revision`,
`conditions`/`health`/`show` signal stability across identical 60 ms ticks,
`Studio.create()` rollback on failed placement, and `off_air_scene === 0`
handling; `just ci` and `just render-sw` pass.
