# [S] Make Control API request schemas, routes, and bearer tokens fail closed

## Goal

Eliminate silent no-op typos on HTTP control requests, silent index clamping,
asymmetric `/items/{id}` vs `/top/items/{id}` routes, API-token self-lockouts
on whitespace/newlines, and full-control token leaks into URL query strings
(`/api/v1/ws?token=` and loopback `/?token=`).

Non-goals: adding bidirectional WebSocket command dispatch, structured
`{ code, message }` error payloads, or atomic compound endpoints (owned by
[control-api-ws-rpc-and-errors](/quest/m0/control-api-ws-rpc-and-errors.md)),
or replacing `--preview-relay` with `/api/v1/moq` (owned by
[same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md)).

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **Silent no-ops on unknown JSON fields**: `ScenePatch`, `CreateScene`,
  `ItemInput`, `ItemPatch`, `AudioPatch`, and `ShowPatch` in
  `rs/moq-studio/src/api.rs:1066-1122` all omit `#[serde(deny_unknown_fields)]`
  (unlike `Collection` TOML structs, `destinations::Patch`, and
  `guests::InviteRequest`). Sending `{"canvas": {"width": 1280, "height": 720, "framerate": 30}}`
  to `PATCH /api/v1/show` (mirroring `GET /api/v1/state`'s shape) or
  `{"mute": true}` to `PATCH /api/v1/audio/{source}` silently returns `200 OK`
  without changing anything.
- **Silent index clamping**: `create_scene`, `update_scene`, and
  `update_item_inner` (`rs/moq-studio/src/api.rs:1168, 1189, 1272`) silently
  clamp out-of-range `index` values instead of failing loud.
- **Asymmetric item routes & dead top-item command**: `PATCH /api/v1/items/{id}`
  and `DELETE /api/v1/items/{id}` (`api.rs:1244-1297`) accept top-layer item
  IDs (`top_only: false`), while `PATCH/DELETE /api/v1/top/items/{id}` reject
  scene item IDs (`top_only: true`). `Command::UpdateTopItem`
  (`rs/moq-studio/src/engine.rs:196, 1911`) is already uncalled, and
  `js/studio/src/api.ts:413-433` only passes `place` to choose between the two
  URLs even though `Id` is globally unique across scenes and `top`.
- **Token self-lockout and URL query leaks**: `ApiConfig::resolve_token`
  (`rs/moq-studio/src/api.rs:84-108`) checks only `!token.is_empty()`, while
  `bearer_token` (`api.rs:661-668`) rejects any token containing whitespace—so
  `--api-token "secret\n"` or `"foo bar"` starts cleanly and rejects every HTTP
  request with `401`. Because arbitrary tokens are not guaranteed to be valid
  RFC 9110 `tchar` tokens, `authenticate` (`api.rs:637-654`) accepts `?token=`
  on `/api/v1/ws` (and compares tokens with non-constant-time `==`),
  `js/studio/src/api.ts:241-243` falls back to `?token=`, and `serve`
  (`api.rs:212`) prints `http://127.0.0.1:8080/?token=...` even though
  `js/studio/src/producer/target.ts:36-46` already parses `#token=...`.

Decided 2026-12-28 (afk, /quest-afk):

- **Strict request schemas & indices (breaking):** ✅ add
  `#[serde(deny_unknown_fields)]` to every control-API request payload struct
  (and ensure WS command payload structs added by
  `control-api-ws-rpc-and-errors` follow the same rule), and reject
  out-of-range `index` (`index > len` on insert; `index >= len` on reorder)
  with `400 Bad Request` instead of clamping (rejected: permissive unknown
  field ignoring or clamping indices).
- **Single canonical item-mutation route (breaking):** ✅ use
  `PATCH /api/v1/items/{id}` and `DELETE /api/v1/items/{id}` for every item
  (scene or top-layer, since `Id` is globally unique), deleting redundant
  `PATCH/DELETE /api/v1/top/items/{id}`, dead `Command::UpdateTopItem`, and
  `Command::DeleteTopItem` (keeping `POST /api/v1/scenes/{id}/items` and
  `POST /api/v1/top/items` for placement), and drop the `place` parameter from
  `Mixer::patchItem` / `Mixer::removeItem` in `js/studio/src/api.ts` (rejected:
  keeping parallel `/top/items/{id}` routes and rejecting top IDs on
  `/items/{id}`, which forces clients to thread layer routing alongside a
  globally unique ID).
- **RFC 9110 `tchar` tokens & zero query-string auth (breaking):** ✅ validate
  `--api-token` / `MOQ_STUDIO_TOKEN` in `ApiConfig::resolve_token` as
  non-empty ASCII RFC 9110 `tchar` (`[!#$%&'*+\-.^_`|~0-9A-Za-z]+`, bounded to
  `<= 256` bytes), compare bearer tokens in constant time, remove `?token=`
  query auth from `/api/v1/ws` (accepting only `Authorization: Bearer` and
  `Sec-WebSocket-Protocol: bearer, <token>`), print `#token=...` on loopback
  startup, and remove `?token=` fallback/parsing in `js/studio/src/api.ts` and
  `js/studio/src/producer/target.ts` (rejected: keeping `?token=` fallback for
  non-tchar tokens, which leaks full-control credentials into access logs).

Implementation steps:

1. **Tighten request structs, bounds, and item routes (`rs/moq-studio/src/api.rs`, `engine.rs`)**:
   - Add `#[serde(deny_unknown_fields)]` to `CreateScene`, `ScenePatch`,
     `ItemInput`, `ItemPatch`, `AudioPatch`, and `ShowPatch`.
   - Reject `index > scenes.len()` in `create_scene`,
     `to >= scenes.len()` in `update_scene`, and `target >= items.len()` in
     `update_item` with `400` instead of clamping.
   - Remove `PATCH /top/items/{id}`, `DELETE /top/items/{id}`,
     `update_top_item`, `delete_top_item`, `Command::UpdateTopItem`, and
     `Command::DeleteTopItem` (ensuring `PATCH/DELETE /api/v1/items/{id}`
     handles both scene and top-layer items cleanly).
2. **Harden API token validation, constant-time auth, and fragment URLs (`rs/moq-studio/src/api.rs`)**:
   - Validate `api_token` in `ApiConfig::resolve_token`: non-empty,
     `<= 256` bytes, every byte an RFC 9110 `tchar`. Leave `preview_token`
     unconstrained by the 256-byte cap (it carries a relay-signed JWT such as
     a 2048-bit RS256 token and is removed by `same-origin-moq-preview`).
   - Implement constant-time byte comparison in `authenticate` (comparing
     lengths and folding XOR across all bytes without short-circuiting).
   - Remove `query_token` and `?token=` handling on `/api/v1/ws`; require
     `Authorization: Bearer` or `Sec-WebSocket-Protocol: bearer, <token>`.
   - Change the loopback startup URL printed by `api::serve` from `/?token=...`
     to `/#token=...`.
3. **Update `js/studio` client (`js/studio/src/api.ts`, `producer/index.ts`, `producer/target.ts`, `producer/studio.ts`, `producer/inspector.ts`, `producer/layers.ts`, tests)**:
   - Remove the `?token=` WebSocket fallback in `Mixer.#listen` (always send
     `Sec-WebSocket-Protocol: ["bearer", token]`, validating token format in
     `entered()` / `addressed()`).
   - Remove `?token=` query parsing in `target.ts` (keep `#token=...` and
     `#mixer=...&token=...`), and handle `window` `hashchange` in
     `js/studio/src/producer/index.ts` so pasting a newly printed `#token=...`
     URL into an already-open tab resolves the new token, strips the fragment,
     and reconnects without a manual reload.
   - Simplify `Mixer.patchItem(id, patch, gesture)` and
     `Mixer.removeItem(id)` to call `/items/${id}` directly, updating callers
     (`producer/studio.ts`, `producer/inspector.ts`, `producer/layers.ts`) and
     tests (`api.test.ts`, `producer/studio.test.ts`, `producer/target.test.ts`).
4. **Update Rust tests and docs**:
   - Update `rs/moq-studio/src/api/test.rs` and add tests for: unknown-field
     `400` rejections on every control route, out-of-range `index` rejections,
     unified `PATCH/DELETE /api/v1/items/{id}` on top items (and `404` on
     removed `/top/items/{id}`), startup rejection of whitespace/newline/non-tchar
     tokens, and `/api/v1/ws?token=...` returning `401`.
   - Update `doc/api.md`, `doc/producer.md`, and `README.md`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md) - moves HTTP mutations to actor-evaluated commands in `api.rs` and `engine.rs`
- [control-api-ws-rpc-and-errors](/quest/m0/control-api-ws-rpc-and-errors.md) - adds structured error codes and WS command payloads (which should also carry `#[serde(deny_unknown_fields)]`)
- [same-origin-moq-preview](/quest/m0/same-origin-moq-preview.md) - removes `--preview-token` and keeps `/api/v1/moq` free of `?token=` URLs
