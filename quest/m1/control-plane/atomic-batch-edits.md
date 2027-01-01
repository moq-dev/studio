# [M] Add atomic multi-op batch edits over HTTP and WebSocket

## Goal

Expose `POST /api/v1/batch` and WebSocket `"op": "batch"` so AI co-directors,
scripts, and `js/studio` can execute an ordered list of durable show edits
(create/update/delete sources, scenes, items, top items, audio, and show
settings) atomically inside a single `moq_scene::Draft` and a single undo entry
with optional `expected_revision` and `gesture` — returning created scene/item
IDs and the updated `ApiState`, or failing whole with zero partial state
mutation on any invalid op, out-of-range index, or stale revision.

Non-goals: batching non-durable operational commands (`live/start`, `guests`,
`destinations`, `recording`, `panic`, `undo`/`redo`) inside a durable
`Collection` draft, allowing unbounded batch sizes, or introducing a separate
RPC protocol that bypasses existing REST/WS validation.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ add `POST /api/v1/batch` and WebSocket `"op": "batch"` backed by one
`moq_scene::Draft`, one undo entry, and optional `expected_revision` so agents
and producers can perform multi-step scene choreography atomically without
live air tearing or undo pollution.

Public API impact: additive `POST /api/v1/batch` route and `"batch"` WebSocket
op. Keep `rs/moq-studio/src/api.rs`, `js/studio/src/api.ts`,
`js/studio/src/contract.ts`, `doc/api.md`, and `README.md` in lockstep.

Implementation steps:

1. **Batch request/response schema & bounds (`rs/moq-studio/src/api.rs`,
   `rs/moq-studio/src/engine/edit.rs`)**:
   - Accept `{ "ops": [...], "label"?: string, "gesture"?: u64 }` on
     `POST /api/v1/batch` (with optional `?expected_revision=<u64>`) and
     `{ "ops": [...], "label"?: string, "gesture"?: u64, "expected_revision"?: u64 }`
     on WS `"op": "batch"`, rejecting unknown fields (`#[serde(deny_unknown_fields)]`),
     empty `ops`, or `ops.len() > MAX_BATCH_OPS` (e.g. `64`, bounded well inside
     the `256 KiB` body limit).
   - Support every durable show mutation op (`put_source`, `delete_source`,
     `add_scene`, `patch_scene`, `delete_scene`, `duplicate_scene`, `add_item`,
     `patch_item`, `delete_item`, `patch_audio`, `patch_show`), plus symbolic
     back-references to scenes created earlier in the same batch (e.g.,
     `"scene": { "batch_index": 0 }` or a clean tagged target enum) so an agent
     can create a scene and place 4 guest layers into it in a single atomic
     request.
   - Return `{ "results": [...], "state": <ApiState> }` where each result
     entry carries any created `scene_id` or `item_id` in op order (or `{}` for
     updates/deletes).
2. **Single-`Draft` atomic execution (`rs/moq-studio/src/engine/program.rs`,
   `rs/moq-studio/src/engine/edit.rs`)**:
   - Evaluate `expected_revision` once up front, construct one
     `moq_scene::Draft` with the batch label, apply each op in order against
     the evolving draft (enforcing `Room::check_revoked` for any guest source
     reference), commit once via `Program::commit`, sync sources once, and
     publish one durable `revision` bump.
   - On any error in op `k`, discard the draft completely so `collection`,
     `history`, `revision`, and `live_heard` remain untouched, returning the
     structured redacted `{ "error": { "code", "message" } }` response.
3. **Client, contract, and docs lockstep (`js/studio/src/api.ts`,
   `js/studio/src/producer/studio.ts`, `js/studio/src/contract.ts`,
   `rs/moq-studio/src/api/test/contract.rs`, `doc/api.md`, `README.md`)**:
   - Expose `mixer.batch(ops, options)` in `js/studio/src/api.ts` (over WS with
     HTTP fallback) and simplify `Studio::create` where appropriate (or keep
     size-wait placement clean while exercising `batch` in `contract.ts`).
   - Add Rust + wire-contract + property tests verifying atomicity on mid-batch
     failures (invalid source, revoked guest, out-of-range index, stale
     `expected_revision`), single undo/redo step rollback for the whole batch,
     batch size bounds, and Rust↔TS contract parity.
   - Document `POST /api/v1/batch` and WS `"batch"` in `doc/api.md` and
     `README.md`.

Validation: `just ci` passes (including `just test-wire`).

## Related

- [Serve machine-readable OpenAPI schema for the control API](/quest/m1/control-plane/openapi-schema.md) - describes `POST /api/v1/batch` for AI co-directors and SDKs
- [Add multiplayer CAS on undo/redo, actor attribution, and conflict recovery](/quest/m1/control-plane/multiplayer-cas-and-actor-undo.md) - shares `expected_revision` and `actor` attribution with batch commits
