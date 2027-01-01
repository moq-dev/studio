# [S] Serve machine-readable OpenAPI schema for the control API

## Goal

Serve a mechanically derived, guaranteed-in-sync OpenAPI 3.1 JSON document at
`GET /api/v1/openapi.json` (authenticated with the standard API bearer token)
covering every `/api/v1` HTTP route, request/response body, query parameter,
error envelope, and WebSocket command/message schema — so AI co-directors,
scripts, and external clients can discover and validate the control API
mechanically without scraping prose docs.

Non-goals: hand-maintaining a separate YAML/JSON file that drifts from
`rs/moq-studio/src/api.rs`, exposing `/api/v1/openapi.json` unauthenticated, or
generating client SDKs inside this repository.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ expose `GET /api/v1/openapi.json` derived directly from `api.rs`'s Rust
types and routes, verified mechanically in CI against live routes and
`contract.ts`.

Public API impact: additive authenticated `GET /api/v1/openapi.json` route
returning `application/json`. Keep `doc/api.md` and `README.md` in lockstep.

Implementation steps:

1. **Derive JSON Schemas directly from `api.rs` types
   (`rs/moq-studio/Cargo.toml`, `rs/moq-studio/src/api.rs`,
   `rs/moq-studio/src/api/schema.rs`)**:
   - Derive schemas directly from the authoritative serde request/response and
     WebSocket structs (`schemars` or `utoipa` — prefer minimal compile-time
     weight and check `deny.toml` licenses cleanly) so adding/renaming a field
     in `api.rs` updates the schema automatically.
   - Assemble the OpenAPI 3.1 document cleanly from the route table + derived
     component schemas (including `ApiState`, `ApiErrorBody`, `WsState`,
     `WsOps`, `WsTick`, `WsAck`, and every WS command payload under
     `components.schemas`).
   - Serve the prebuilt/cached JSON bytes at `GET /api/v1/openapi.json` behind
     bearer-token auth (rejecting query strings consistently with other read
     routes).
2. **Mechanical completeness tests (`rs/moq-studio/src/api/test/contract.rs`,
   `rs/moq-studio/tests/docs.rs`, `js/studio/src/contract.ts`)**:
   - Assert every HTTP route registered in `api.rs`'s router (except internal
     static fallback) appears in `/api/v1/openapi.json` with matching HTTP
     methods, and every documented path in `/api/v1/openapi.json` exists in the
     router.
   - Validate live `GET /api/v1/state`, `GET /api/v1/health`, and `contract.ts`
     sample payloads against the returned JSON schemas so wire drift fails CI
     immediately.
3. **Docs lockstep (`doc/api.md`, `README.md`)**:
   - Document `GET /api/v1/openapi.json` under Status and preview routes.

Validation: `just ci` passes (including `rust-deny`, `rust-docs`, and
`rust-wire`).

## Related

- [Add atomic multi-op batch edits over HTTP and WebSocket](/quest/m1/control-plane/atomic-batch-edits.md) - schema covers `POST /api/v1/batch` once landed
- [Add multiplayer CAS on undo/redo, actor attribution, and conflict recovery](/quest/m1/control-plane/multiplayer-cas-and-actor-undo.md) - schema covers `actor` and undo/redo `expected_revision`
