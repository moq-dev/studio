# [M] Build Web Producer Studio UI

## Goal

The `/` view of `js/studio` gives one or more producers a responsive,
zero-install browser studio connected to a headless `moq-studio` mixer over
its HTTP + WebSocket API and to the MoQ relay via `@moq/watch` and
`@moq/room`: live program preview with direct layer manipulation, scene
switching and off-air editing, combined layers + inline audio mixer, guest
invite/greenroom management, host self-publishing from the same tab, and
one-click Go Live, RTMP/WHIP egress, recording, and health controls.

Non-goals: desktop-style dockable panels, multi-bus audio scene matrices,
dual-format canvas editing, or custom frontend frameworks beyond TypeScript +
`@moq/signals` + Vite.

## Plan

Settled 2026-12-27 (delegated by maintainer): ✅ TypeScript + `@moq/signals` +
Vite in `js/studio`, matching `moq/js/*` conventions with zero React/Solid
overhead.

Implementation steps:

1. **Mixer API + WebSocket client (`js/studio/src/api.ts`)**:
   - Connect to the configured mixer URL + bearer token (auto-detecting
     same-origin when served by `moq-studio --web-dir`, or accepting
     `#mixer=<url>&token=<tok>` / settings form for hosted UI).
   - Maintain reactive `@moq/signals` state from `GET /api/v1/ws` (collection,
     program/off-air scene, source statuses, audio peak levels, guests,
     egress destinations, recording, health) with automatic reconnect.
2. **Live Program Stage & Direct Layer Editing**:
   - Query `GET /api/v1/preview` on connect.
     - When `mode === "moq"`, play only the private preview broadcast via
       `@moq/watch` with the returned relay URL and read-only preview token.
     - When `mode === "frame"` (including open-read relays) **or** the
       browser cannot connect to or play the private stream, fetch throttled
       JPEGs from `/api/v1/preview/frame` with the API bearer header. Keep
       the same interactive stage even if the relay disconnects.
   - Render a lightweight SVG/HTML interactive overlay over the video canvas
     for selecting, dragging, resizing (aspect-preserving by default,
     Shift to unlock, fit-inside-box on source swap), cropping, locking, and
     reordering layers, sending coalesced ID-addressed `PATCH /api/v1/items/{id}`
     calls for scene items with optimistic local transforms and Undo/Redo
     (`Ctrl/Cmd+Z`).
   - Show always-on-top layers separately. Add via `POST /api/v1/top/items`
     and edit, restack or remove via `PATCH /api/v1/top/items/{id}` or
     `DELETE /api/v1/top/items/{id}`.
     Mark these changes as live across scenes, including during off-air edits.
3. **Scene Strip, Combined Layers + Audio Mixer, & Inspector**:
   - Bottom scene strip for one-click cut/transition, add/rename/duplicate/remove
     scenes, and transition picker (`fade`, `slide`, `wipe`, duration).
   - Left **Layers + Audio** column: each layer shows visibility toggle, lock,
     reorder, status dot, and (for audio-bearing sources) an inline live
     level meter, mute button, and gain slider; plus pan/delay in the
     layer's inspector.
   - Right **Inspector** for selected layer shape/border/shadow/opacity,
     source swap (fitting inside existing box), text editing, and media
     controls. Send `POST /api/v1/sources/{id}/play` or
     `POST /api/v1/sources/{id}/stop` for **Play** and **Stop**. Use the
     source name as its ID and persist looping via `PUT /api/v1/sources/{name}`.
4. **Add Sources, Guests, & Host Self-Publish**:
   - Add popover/drawer for connected room guests (`camera` / `screen`),
     arbitrary MoQ broadcast paths, media/image file paths, text lower-thirds,
     solid colors, and nested scenes.
   - **Guests** panel: invite by name (QR code + copy link), live guest
     preview tiles, add-to-scene, mute and revoke. Keep a staged guest
     unheard until Take, Cut, direct placement on program or explicit **Hear**.
   - Bind **Hear** to `heard && !muted`. Send one `PATCH /api/v1/audio/{source}`
     with `{ heard: true, muted: false }` to bring in off-camera audio and
     `{ heard: false, muted: true }` to silence it. A later Take or Cut
     cannot undo that mute.
   - **Join as Host** toggle using `@moq/room` `Local` right inside the
     producer tab so a solo creator can publish their own camera, mic, and
     screen into the show without opening a second tab.
5. **Top Bar (Panic, Go Live, Destinations, Recording, Health)**:
   - Keep **Panic** visible. One click sends only `POST /api/v1/panic`.
     Show the resulting blank program, muted microphones and guests, and
     hidden top layers together from the actor's state update.
   - One-click **Go Live** / **End Stream**, **REC** toggle, **Destinations**
     drawer (add/toggle/remove RTMP, RTMPS, WHIP + codec/quality), **Show
     Settings** (canvas resolution/fps), and compact **Health** popover.
     Offer AAC only for RTMP/RTMPS, including on Linux. WHIP uses Opus.
6. **Tests**:
   - Exercise media and top-layer controls against the API client. Check
     off-air guest placement sends no Hear command and Panic sends a single
     request even mid-transition.
   - Turn Hear off, switch A → B → A and verify the toggle stays off.
     Simulate a refused MoQ connection and check the stage displays
     authenticated JPEGs even with a MoQ descriptor.
   - Unit/component tests (`bun test`) for the API/WS client, optimistic
     layer geometry/fit-on-swap math, and state reducer, plus a build check
     (`bun run check && bun run --cwd js/studio build`).

## Required

- [Expose authenticated HTTP and WebSocket JSON control API](/quest/m0/mixer/http-ws-control-api.md) - defines the core HTTP/WS contract, preview endpoint, and ID-addressed edit routes
- [Wire MoQ guest rooms and per-guest mix-minus return feeds](/quest/m0/mixer/guests-and-mix-minus.md) - provides `/api/v1/guests/*` and guest roster state
- [Wire moq-egress (RTMP/WHIP with AAC) and single-program fMP4 recording](/quest/m0/mixer/egress-and-recording.md) - provides `/api/v1/destinations/*` and `/api/v1/recording/*`
- [Unify js/join into js/studio and fix renewal/error bugs](/quest/m0/web/guest-join-and-fixes.md) - establishes the unified `js/studio` package and `/join` route
