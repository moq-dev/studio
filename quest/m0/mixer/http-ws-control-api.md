# [M] Expose authenticated HTTP and WebSocket JSON control API

## Goal

`moq-studio --listen <addr>` exposes a clean, versioned HTTP + WebSocket JSON
control API (protected by bearer-token authentication and TLS for non-loopback
binds) for the Web Producer UI, scripts, and AI agents to inspect state with
stable scene/item IDs, stream live audio meters and health updates, edit
scenes/sources/audio by ID, cut/transition, fetch producer preview credentials
(or throttled JPEG frames when a private preview is unavailable), and optionally
serve the built static Web UI (`--web-dir`).

Non-goals: carrying live high-framerate MoQ media streams over WebSocket,
implementing guest or destination/recording backend
routes (registered on this router by
[Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md)
and
[Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording](/quest/m0/mixer/egress-and-recording.md)),
multi-tenant routing across multiple shows, or maintaining the legacy
Unix-socket AccessKit `egui` control server.

## Plan

Decided 2026-12-27 (maintainer `/quest-plan`): ✅ HTTP + WebSocket JSON API
on the mixer with bearer-token auth for control, state and preview access.
MoQ carries live streams (rejected: MoQ-native control tracks over the relay).

Implementation steps:

1. **HTTP + WS server & transport security (`axum`, `rs/moq-studio/src/api.rs`)**:
   - Add CLI flags `--listen <addr>` (default `127.0.0.1:8080`),
     `--api-token <token>` / `MOQ_STUDIO_TOKEN`, `--tls-cert <pem>` /
     `--tls-key <pem>`, `--allow-insecure-http` (explicit opt-in strictly for
     running behind a TLS-terminating reverse proxy such as Caddy/Nginx/Cloudflare
     Tunnel), `--cors-origin <origin>`, `--preview-token <token>` (optional
     read-only credential scoped to `<broadcast>.preview`), and
     `--web-dir <dir>` (serve `index.html` at `/` and `join/index.html` at
     `/join` and `/join/`).
   - Require `Authorization: Bearer <token>` on every `/api/v1/*` HTTP route
     except liveness and on WebSocket upgrades (accepting
     `Sec-WebSocket-Protocol` or `?token=` where browser WebSocket APIs
     cannot set headers).
   - On loopback (`127.0.0.1`/`::1`), generate a random token if unset and
     print the ready-to-open URL. On any non-loopback bind, **refuse to start**
     unless `--api-token` is explicitly provided AND either `--tls-cert` +
     `--tls-key` are configured or `--allow-insecure-http` is explicitly set
     (preventing accidental cleartext transmission of bearer tokens/stream
     keys and browser Secure Context / mixed-content failures).
2. **ID-preserving API DTOs & core routes**:
   - Define dedicated JSON DTOs (`ApiState`, `ApiCollection`, `ApiScene`,
     `ApiItem`) that explicitly serialize stable `SceneId` and `Item::id`
     values (since `moq_scene`'s `Scene::id` and `Item::id` are
     `#[serde(skip)]` in `show.toml`), along with active program/off-air
     `SceneId`s (`null` for blank), ordered top items, undo/redo labels,
     media playback state, source statuses, and health/live status.
   - `GET /api/v1/health` (unauthenticated liveness), `GET /api/v1/state`
     (full `ApiState`), and `GET /api/v1/ws` (pushes initial `ApiState`,
     subsequent revisions on change, and throttled ~15–20 Hz peak audio level
     meters and health ticks).
   - This HTTP/session quest owns private MoQ preview publication and grant
     verification. `GET /api/v1/preview` may return
     `{ mode: "moq", url, broadcast, token }` only for a hidden,
     producer-only preview path after a dedicated `--preview-token` has been
     verified. Strip publish credentials from the relay URL, never reuse a
     publish token or sign the sibling preview path with the room key, and
     withdraw the preview grant when the relay disconnects. Keep the private
     preview isolation and grant tests in this quest.
   - Without a relay, with open reads, without a dedicated token or with
     unverified access rules, return
     `{ mode: "frame", url: "/api/v1/preview/frame" }`. The actor engine
     supplies only this authenticated JPEG fallback and never announces an
     unverified preview publication.
   - Serve throttled stage JPEGs via authenticated `GET /api/v1/preview/frame`
     in **both** modes so a browser that cannot reach the relay can still
     preview. Set `Cache-Control: no-store` on both preview endpoints.
   - Map ID-addressed JSON mutations to actor commands. Use `moq_scene::Draft`
     for collection edits and **preserve existing `SceneId` and `Item::id`**
     across drags and property edits.
     - `POST /api/v1/scenes` (create), `PATCH /api/v1/scenes/{id}` (rename/reorder), `DELETE /api/v1/scenes/{id}`
     - `POST /api/v1/scenes/{id}/take`, `/cut`, `/off-air`
     - `POST /api/v1/scenes/{id}/items` (returns `item_id`), `PATCH /api/v1/items/{id}` (rect, crop, visible, locked, shape, filters, source swap, restack), `DELETE /api/v1/items/{id}`
     - `POST /api/v1/top/items`, `PATCH /api/v1/top/items/{id}`,
       `DELETE /api/v1/top/items/{id}` map to `AddTopItem`, `UpdateTopItem`,
       `DeleteTopItem` with the same payloads and ID rules as scene items.
       Top items always edit program. Off-air scene edits leave `heard`
       unchanged. Take, Cut and direct program placement set `heard = true`
       for newly visible sources in the same revision, preserving `muted`.
     - `PUT /api/v1/sources/{name}`, `DELETE /api/v1/sources/{name}`, `PATCH /api/v1/audio/{source}` (`heard`, `gain`, `muted`, `pan`, `delay`)
       Use `muted: true` to silence a source across scene switches.
       Require a producer patch clearing `heard` to include `muted: true`
       in the same edit. Guest revocation is a separate actor action.
     - `POST /api/v1/sources/{id}/play`, `POST /api/v1/sources/{id}/stop`
       dispatch `Play` and `Stop` for a media source (`id` is its name).
     - `POST /api/v1/panic` sends one `Panic` command to mute mics and
       guests, hide all top items and cut to blank in one revision.
     - `PATCH /api/v1/show` (canvas size/fps, transition)
     - `POST /api/v1/undo`, `POST /api/v1/redo`
     - `POST /api/v1/live/start`, `POST /api/v1/live/stop`
   - Structure the `axum::Router` cleanly so sibling quests mount
     `/api/v1/guests/*`, `/api/v1/destinations/*`, and `/api/v1/recording/*`
     under the same bearer-auth middleware.
3. **Security and bounds**:
   - Cap JSON request body sizes (256 KiB), bound concurrent WS clients, and
     redact relay publish and preview tokens and destination secrets from `ApiState`,
     logs, and errors.
4. **Tests**:
   - Integration tests covering bearer auth enforcement, non-loopback TLS /
     `--allow-insecure-http` refusal, ID preservation across `PATCH /api/v1/items/{id}`
     and `POST /api/v1/undo`/`redo`, WebSocket event delivery, secret redaction, and
     oversized payload rejection.
   - Verify both preview endpoints refuse unauthenticated requests. Check
     JPEG mode with no relay, open reads, a publish-only token or only a
     room key. Check private MoQ mode with a preview token and no room.
     Verify authenticated frame requests return JPEGs in both modes.
   - Drive playback, top-item creation, restacking and deletion over HTTP.
     Trigger Panic mid-transition with an audible guest and a visible top
     item. Assert one WS revision shows muted inputs, hidden items and
     blank program together, with streaming still live.

## Related

- [Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md) - mounts `/api/v1/guests/*` on this router
- [Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording](/quest/m0/mixer/egress-and-recording.md) - mounts `/api/v1/destinations/*` and `/api/v1/recording/*` on this router
- [Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md) - primary consumer of this API
