# [M] Serve producer program and off-air preview over same-origin MoQ WebSocket

## Goal

Replace the `--preview-relay` / `--preview-token` two-connection auth probe
with a same-origin, bearer-authenticated MoQ-over-WebSocket endpoint
(`/api/v1/moq`) on `moq-studio`'s existing HTTP/TLS listener, serving live
video and audio for both `program` and `off-air` editing directly to
`js/studio`, while retaining `GET /api/v1/preview/frame` JPEG snapshots for
CLI/AI agents and simple fallback.

Non-goals: removing `/api/v1/preview/frame` or thumbnail `/frame` JPEG routes,
hosting public viewer fan-out on the control listener (viewer fan-out stays on
`--relay`), or changing guest `/join/` relay rooms.

## Plan

Decided 2026-12-28 with the maintainer (`/quest-plan`):

- **Preview transport & CLI:** ✅ replace `--preview-relay` and
  `--preview-token` with same-origin MoQ-over-WebSocket (`/api/v1/moq`)
  carrying `program` + `off-air`, keeping `/api/v1/preview/frame` JPEG for
  agents/fallback (rejected: keeping both `/api/v1/moq` and
  `--preview-relay`; keeping `--preview-relay` and 8 fps JPEG fallback as-is).

Implementation steps:

1. **Mount `/api/v1/moq` on the Axum control server with in-band preview tickets (`rs/moq-studio/src/api.rs`)**:
   - Have authenticated `GET /api/v1/preview` mint a short-lived, read-only
     opaque preview ticket (bounded in-memory table with expiry, scoped
     strictly to subscribing to `program` and `off-air`, never accepted by
     `/api/v1/*` control routes) and return `{ mode: "moq", url: "/api/v1/moq", program: "program", off_air: "off-air", token: "<ticket>", frame: "/api/v1/preview/frame" }`
     with `Cache-Control: no-store`.
   - Upgrade `/api/v1/moq` WebSocket connections using standard MoQ subprotocol
     negotiation (`moq_tokio::websocket::Options`, matching
     `moq/rs/moq-relay/src/websocket.rs`), enforcing `MAX_WS_CLIENTS` /
     unauthenticated-handshake bounds. Validate the preview ticket **in-band
     from MoQ `SETUP` credentials** (`moq_tokio::server::Request`)—never
     requiring the full-control API token in `?token=` URLs that land in
     reverse-proxy access logs—and reject missing, invalid, or expired tickets
     before accepting the session. Grant accepted sessions read-only
     subscribe scope to `program` and `off-air` only (never publishable by the
     browser client, never exposing guest room internals).
2. **Publish on-demand `off-air` preview broadcast and allow canvas edits under preview demand (`rs/moq-studio/src/engine.rs`)**:
   - Expose a preview-scoped `moq_net::origin::Consumer` from `Engine` carrying
     `program` (reusing the existing program encoder—zero extra encode cost)
     and an `off-air` broadcast whose video encoder opens **only** while both
     `off_air_scene.is_some()` and a subscriber demands it (idle/zero cost
     otherwise).
   - Ensure `program` video demand from `/api/v1/moq` activates the existing
     program video encoder cleanly even when not live on `--relay`, and stops
     it cleanly when the last preview/recording/live subscriber leaves.
   - Update `Program::fit_canvas` (`rs/moq-studio/src/engine.rs:2088-2095`) so
     standing preview-only encoder demand (when `self.live == LiveState::Off`
     and not opening for a live stream) does **not** reject `PATCH /api/v1/show`
     or canvas undo/redo; instead, cleanly tear down and rebuild the program
     (and off-air) preview encoders on a canvas change, matching how the
     recording path already handles off-air canvas changes.
3. **Delete `--preview-relay` and `--preview-token` machinery (`rs/moq-studio/src/main.rs`, `api.rs`)**:
   - Remove `--preview-relay`, `--preview-token`, `publish_preview`,
     `preview_session`, `refuse_open_reads`, `preview_token_is_distinct`,
     `private_preview_grant`, `static_preview`, `Advertised`, and
     `Credential::Preview`.
4. **Update `js/studio` producer stage (`js/studio/src/producer/preview.ts`, `player.ts`, `stage.ts`)**:
   - Fetch the short-lived preview ticket from `GET /api/v1/preview` and pass
     it in-band via `@moq/net`'s existing `new Net.Connection({ url, versions: [VERSION], tokens: [token] })`
     to `/api/v1/moq` (re-fetching a fresh ticket on reconnect/expiry); switch
     the watched broadcast between `program` and `off-air` when
     `off_air_scene` changes, instead of tearing down MoQ and dropping to
     silent 8 fps JPEGs.
   - Remove the 10-second `GET /api/v1/preview` re-polling timer while
     connected; keep JPEG `/preview/frame` fallback only while the browser
     cannot decode WebCodecs or before the first MoQ frame paints.
5. **Docs and tests**:
   - Update `README.md`, `doc/api.md`, `doc/producer.md`, and
     `doc/deployment.md` (removing `--preview-relay` / `--preview-token` setup
     and documenting reverse-proxy WebSocket pass-through for `/api/v1/moq`).
   - Add integration tests verifying: `/api/v1/moq` rejects missing, invalid,
     or expired tickets before accepting a session; preview tickets cannot
     authenticate `/api/v1/state` or mutations; authenticated clients receive
     `program` and `off-air` frames over `/api/v1/moq` without any external
     `--relay`; `PATCH /api/v1/show` and canvas undo/redo succeed while a
     producer preview is attached off air (rebuilding the preview encoder);
     clients cannot publish into the mixer over `/api/v1/moq`; and closing the
     client releases encoder demand.

Validation: `just ci` and `just render-sw` pass.

## Related

- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - cleans up CLI flag parsing in `main.rs`
- [pooled-gpu-export-and-readback](/quest/m1/perf/pooled-gpu-export-and-readback.md) - optimizes GPU export and caches remaining JPEG `/frame` requests
