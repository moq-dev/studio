# [M] Wire MoQ guest rooms and per-guest mix-minus return feeds

## Goal

Headless `moq-studio` manages a MoQ guest room end-to-end: loading or
generating a room-scoped ES256 signing key, minting and automatically
renewing generation-scoped guest invite tokens (`--room`, `--room-key`,
`--join-page`, `--guest-expiry`), discovering joining participants' camera
and screen broadcasts as mixer sources, revoking removed guests across
restarts, and publishing `.program` video plus per-guest `.return/<name>/<gen>`
mix-minus audio (program audio bus minus that guest's own microphone).

Non-goals: multi-relay failover room tracking (failover relays dropped from
`m0`), or the guest browser page itself (owned by
[Unify js/join into js/studio and fix renewal/error bugs](/quest/m0/web/guest-join-and-fixes.md)).

## Plan

Reuse and streamline the proven room/JWT/renewal logic in
`rs/moq-studio/src/guests.rs` onto the new actor `Engine` and simplified
per-source audio bus:

1. **Room & key lifecycle**:
   - Support `--room <path>`, `--room-key <path>` (or auto-generating a
     room-scoped ES256 JWK in app/show state when asked via CLI/API),
     `--join-page <url>` (default `https://join.studio.moq.dev/`),
     and `--guest-expiry` (default `4h`, min `1m`).
   - Only use the mixer's own `/join/` address when explicitly supplied
     via `--join-page`. Serving `--web-dir` locally must never put a
     localhost URL in a remote guest's invite by default.
   - Refuse keys whose scope reaches outside the configured room prefix.
   - Persist revoked guest generations beside the room key (`room.guests.toml`)
     so a kicked guest stays unrenewed across restarts.
2. **Participant discovery, safe audio gating, & HTTP API wiring**:
   - Subscribe to the room namespace following `@moq/room` (`{name}/camera.hang`
     and `{name}/screen.hang`).
   - Auto-discovered joining guest sources start in **no scene** and with
     `Audio::heard = false`, including after off-air placement. Set
     `heard = true` when the source appears on program (Take, Cut or direct
     placement), or via explicit **Hear** (`PATCH /api/v1/audio/{source}`).
     Preserve a producer's mute across every scene switch.
   - Removing or revoking a guest (`take_off` / `DELETE /api/v1/guests/{name}`)
     removes their layers from all scenes and the top layer, sets
     `heard = false` (leaving `muted` untouched), stops
     token renewal, and ends their return feed.
   - Expose connected and invited guests (name, generation, camera/screen
     broadcast status, renewal health) in `ApiState` / `StateSnapshot` and
     mount `POST /api/v1/guests/invite` and `DELETE /api/v1/guests/{name}` on
     the authenticated API router.
3. **Mix-minus return feeds**:
   - Publish `.program` video once over the room's dedicated session (never
     the studio's own credentials) and encode one 64 kbps Opus mix-minus
     track per active guest at `.return/<name>/<gen>` excluding that guest's
     camera audio strip while keeping their screen audio and all other
     program sounds.
4. **Tests**:
   - Check hosted invite URLs with and without local `--web-dir` and an
     explicit self-hosted override. Verify a guest tone stays out of the
     program and other guests' returns during off-air edits, enters on
     Take or explicit **Hear**, and disappears on revocation.
   - End-to-end test against a local `moq-relay` + `moq-auth` server
     verifying invite minting, live token renewal without reconnect,
     revocation stopping renewal + return feed, and mix-minus audio
     excluding the guest's own tone while carrying another source's tone.

## Required

- [Build actor-owned headless Engine on moq_mux::Clock](/quest/m0/mixer/actor-engine-and-program-clock.md) - provides the actor engine, program broadcast, and per-source audio bus
- [Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md) - provides the authenticated `axum` router and `ApiState` DTOs where `/api/v1/guests/*` mounts

## Related

- [Unify js/join into js/studio and fix renewal/error bugs](/quest/m0/web/guest-join-and-fixes.md) - browser guest client connecting to this room
- [Build Web Producer Studio UI](/quest/m0/web/producer-studio-ui.md) - consumes `/api/v1/guests/*` and guest roster state
