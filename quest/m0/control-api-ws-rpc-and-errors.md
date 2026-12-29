# [M] Add bidirectional WebSocket commands, structured API errors, and atomic compound ops

## Goal

Upgrade `/api/v1` and `js/studio` so producers and AI agents get structured
error diagnostics, atomic compound operations (`duplicate scene`,
`create + place source`), and low-latency bidirectional WebSocket command
dispatch for drags/sliders—while keeping the existing HTTP REST endpoints for
scripts and `curl`.

Non-goals: dropping HTTP REST routes in favor of a single `/api/v1/rpc`
endpoint, or changing preview transport (owned by
[same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md)).

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **External control-plane contract:** ✅ keep HTTP REST routes for
  scripts/`curl` + add bidirectional WebSocket commands, structured redacted
  `{ code, message, field? }` errors, and atomic compound ops (rejected:
  replacing REST routes with a single JSON-RPC endpoint; keeping one-way WS
  and fixing internals only).

Implementation steps:

1. **Structured, secret-safe API errors (`rs/moq-studio/src/api.rs`, `api/outputs.rs`)**:
   - Replace `ApiError`'s static `"invalid control request"` dismissal with a
     typed error enum mapping engine/validation/conflict/not-found errors to
     stable machine-readable `code` strings (e.g., `not_found`,
     `invalid_input`, `conflict`, `busy`, `precondition_failed`, `internal`),
     appropriate HTTP status codes (`400`, `404`, `409`, `500`), and safe
     messages built from fixed templates / allowlisted domain error variants
     (plus `redact_text` as defense in depth). Never echo raw Serde
     `JsonRejection` text, parser input snippets, or raw ingest/destination
     error strings—especially on `/api/v1/destinations*` routes where a bare
     stream key or WHIP path in the wrong field would bypass `redact_text`.
2. **Atomic compound operations (`rs/moq-studio/src/api.rs`, `engine.rs`)**:
   - Add `POST /api/v1/scenes/{id}/duplicate` (copies scene + all items in one
     atomic edit / single undo entry).
   - Support atomic single-undo create-and-place (`PUT /sources/{name}` +
     `POST /scenes/{id}/items` sharing a `gesture` ID, or an atomic
     create-and-place endpoint for sources whose dimensions are immediately
     known such as `color`, `text`, `scene`, and already-probed sources). For
     newly added `media`, `image`, or `broadcast` sources whose natural size
     is unknown until opened, preserve accurate aspect ratio (e.g., portrait
     phone clips) by waiting on proactive `TelemetrySnapshot` (`size`) up to
     the bounded timeout before placing (using the same `gesture` so create +
     place still undo as one step), never forcing a 16:9 `WIDESCREEN` box
     prematurely.
3. **Bidirectional WebSocket command dispatch (`rs/moq-studio/src/api.rs`)**:
   - Extend `/api/v1/ws` to accept JSON command frames from authenticated
     clients (`{ "type": "cmd", "id": "...", "op": "...", "params": ... }`,
     covering at least `patch_item`, `patch_audio`, `take`, `cut`, `off_air`,
     `undo`, `redo`, `panic`, and scene/item/source mutations) and reply with
     compact `{ "type": "ack", "id": "...", "ok": true, "revision": N, "result"?: ... }`
     or `{ "type": "ack", "id": "...", "ok": false, "error": { "code", "message" } }`
     messages—without re-sending the entire `ApiCollection` on every drag tick
     (the WS `state` stream delivers the updated revision once).
   - Keep `MAX_BODY_BYTES` / per-message frame size bounds and auth parity
     between HTTP and WS.
4. **Simplify `js/studio` client (`js/studio/src/api.ts`, `producer/studio.ts`)**:
   - Route interactive drags/sliders (`patchItem`, `patchAudio`) and queued
     edits over the open WebSocket when connected (falling back cleanly to
     HTTP if needed), simplifying `#queue` and reducing drag latency.
   - Surface structured server `error.message` in `RequestError` / producer
     notices instead of generic `"the mixer refused it"`.
   - Use atomic `duplicateScene`, remove the 100 ms
     `GET /sources/{name}/frame` thumbnail-polling loop in `Studio.#size()`
     in favor of waiting on proactive `TelemetrySnapshot` `conditions[name].size`
     (with a shared `gesture` across `putSource` + `addItem` so creating and
     placing a portrait clip gets the right aspect ratio and undoes as one
     step).
5. **Docs and tests**:
   - Update `doc/api.md`, `doc/producer.md`, and `README.md` with the WS
     command/ack protocol, error schema, and compound routes.
   - Add Rust integration tests (`rs/moq-studio/src/api/test.rs`,
     `api/test/outputs.rs`) and JS unit tests (`js/studio/src/api.test.ts`,
     `producer/studio.test.ts`) covering WS commands, structured secret-safe
     errors (verifying bare stream keys in wrong JSON fields and WHIP URL
     paths never appear in responses), portrait-source create-and-place
     aspect ratio + single-undo behavior, and single-undo `duplicateScene`.

Validation: `just ci` and `just render-sw` pass.

## Required

- [Split show state from telemetry and move edits inside the actor by stable ID](/quest/m0/state-telemetry-and-id-edits.md) - provides actor-evaluated semantic commands, split `ShowState`/`TelemetrySnapshot` channels, and proactive source dimensions

## Related

- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - eliminates the remaining preview/thumbnail polling overhead in `js/studio`
