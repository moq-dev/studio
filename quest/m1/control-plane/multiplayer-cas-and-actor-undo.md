# [M] Add multiplayer CAS on undo/redo, actor attribution, and conflict recovery

## Goal

Make concurrent multi-producer and AI co-director editing safe on top of
`moq-scene`'s linear `History`:

- `POST /api/v1/undo`, `POST /api/v1/redo`, and WebSocket `undo`/`redo` accept
  optional `expected_revision` so a producer or agent never accidentally undoes
  another collaborator's newer edit.
- Durable edits carry an optional sanitized client `actor` label (from HTTP
  `X-Studio-Actor` or WebSocket client identity), surfaced in `ApiState`'s
  `undo`/`redo` entries and recent-edit metadata so producers and AI
  co-directors can see who made the latest change.
- `js/studio` sends `expected_revision` on discrete edits and undo/redo, warns
  clearly before or on `409 Conflict` when another producer edited the show,
  and resyncs cleanly without silently clobbering concurrent work.

Non-goals: per-client out-of-order selective undo (breaks `moq-scene::History`
linearity and inversion guarantees), multi-tenant user accounts or per-user
bearer tokens, or live cursor broadcasting.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ keep linear `History` + add `expected_revision` on `undo`/`redo` + optional
client `actor` attribution + `js/studio` CAS on discrete edits and conflict
recovery (rejected: per-client selective out-of-order undo; skipping undo/CAS
safety).

Public API impact:
- `POST /api/v1/undo` and `POST /api/v1/redo` accept optional
  `?expected_revision=<u64>` (and WS `undo`/`redo` accept optional
  `{ "expected_revision": <u64> }`).
- Optional `X-Studio-Actor` HTTP header (bounded, sanitized ASCII/UTF-8 display
  label, e.g. 1–64 printable non-control chars) and optional WS `"hello"` /
  command `"actor"` field; `ApiState` exposes structured `undo` / `redo`
  metadata (`{ "label": string, "actor": string | null }` or additive `last_actor`
  — settle exact clean pre-1.0 shape in lockstep across Rust, TS, `contract.ts`,
  and `doc/api.md`).

Implementation steps:

1. **Carry optional `actor` on `History` entries (`rs/moq-scene/src/edit.rs`
   or `rs/moq-studio/src/engine/program.rs`)**:
   - Store `actor: Option<String>` alongside each undo entry (either on
     `moq_scene::Edit` / `History` entry metadata or tracked in lockstep in
     `ShowDoc` so `moq-scene` stays minimal and `History` projection on guest
     removal keeps attribution aligned).
   - Validate/sanitize `actor` (trimmed, non-empty, max 64 chars, no control
     characters; reject invalid `X-Studio-Actor` with `400 invalid_input`
     rather than silently truncating or allowing header injection).
2. **Guarded `undo` / `redo` CAS (`rs/moq-studio/src/engine/program.rs`,
   `rs/moq-studio/src/api.rs`)**:
   - Extend `Command::Undo` and `Command::Redo` to carry
     `expected_revision: Option<u64>`, returning `409 conflict` without
     mutating history when `expected_revision != Some(self.doc.revision)`.
   - Update `api.rs` HTTP routes (`POST /api/v1/undo`, `POST /api/v1/redo`)
     and WS `ws_command` (`undo`, `redo`) to accept `expected_revision` (while
     still rejecting unknown query params/fields with `400`).
   - Surface the next undo/redo entry's `label` and `actor` (plus `last_actor`
     for the current revision) in `ApiState` / `WsState`.
3. **Multiplayer CAS & UX in `js/studio` (`js/studio/src/api.ts`,
   `js/studio/src/producer/{state.ts,studio.ts,topbar.ts,fake.ts}`)**:
   - Assign a stable tab/producer actor label (defaulting to a concise client
     tag or editable producer name stored in `sessionStorage`, sent via
     `X-Studio-Actor` / WS).
   - Send `expected_revision` on discrete structural mutations (scene/item
     delete, reorder, rename, swap, source delete, show settings, and
     undo/redo) while leaving high-frequency continuous drag/slider gestures
     optimistic so smooth drags don't stutter.
   - Surface `undo`/`redo` tooltip attribution (e.g., `"Undo Move layer (by AI
     Co-Director)"`) and display an actionable non-destructive notice when a
     `409 Conflict` occurs due to a concurrent collaborator edit.
4. **Tests & docs lockstep**:
   - Add Rust + `contract.ts` + `js/studio` unit tests covering concurrent two-
     client edit + guarded undo (`409` on stale revision, success on fresh
     revision), `actor` validation and propagation across undo/redo and guest
     removal history projection, and `js/studio` conflict handling.
   - Update `doc/api.md`, `doc/producer.md`, and `README.md` in lockstep.

Validation: `just ci` passes (including `just test-wire` and `_test-js`).

## Related

- [Add atomic multi-op batch edits over HTTP and WebSocket](/quest/m1/control-plane/atomic-batch-edits.md) - compound edits produce one attributed undo entry
- [Serve machine-readable OpenAPI schema for the control API](/quest/m1/control-plane/openapi-schema.md) - exposes the updated undo/redo and actor schema
