# [M] Harden control API limits, secret redaction, and guest lifecycle invariants

## Goal

Fix verified DoS, credential-redaction, revoked-guest, revision-desync,
shutdown-timeout, and error-classification bugs in `rs/moq-studio`'s HTTP/WS
control plane and guest room manager (`api.rs`, `guests.rs`,
`engine/guests.rs`, `doc/api.md`), prune dead desktop-era room code, and add
targeted regression tests for every defect.

Non-goals: deleting `api.rs:275-357`'s hand-rolled HTTP/1.1 WebSocket upgrade
helpers (tracked upstream in
[adopt-moq-tokio-ws-upgrade](/quest/m1/adopt-moq-tokio-ws-upgrade.md)), guest
return audio clock sync (handled in
[audio-pipeline-sync-and-isolation](/quest/m0/audio-pipeline-sync-and-isolation.md)),
or new Guest/WS `klaw` models and full CAS matrix `proptest` expansion
(sequenced into `m1` in
[api-egress-and-web-verification-proofs](/quest/m1/api-egress-and-web-verification-proofs.md)
per the settled `m0`/`m1` split).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): group the
control-plane security/protocol fixes with the guest room lifecycle fixes and
targeted regression tests in `m0`, while placing the new Guest+Program and WS
settlement `klaw` models and full CAS matrix expansion in `m1` (rejected:
splitting `api.rs` and `guests.rs` into separate quests despite shared
`live_heard`/revision/error seams; keeping dead desktop-era
`Room::leave`/`carry_removals_to` code).

### Verified defects to fix

1. **Unauthenticated `/api/v1/moq` handshake DoS & multi-use preview tickets (`rs/moq-studio/src/api.rs:42, 183, 370-420, 1054-1071`, `doc/api.md:72`)**:
   - `/api/v1/moq` acquires one of only `MAX_MOQ_HANDSHAKES = 4` global permits
     before authentication and holds it for up to 10s, letting 4 idle
     unauthenticated sockets lock out all legitimate producers (`503`).
   - Preview tickets are checked via `tickets.get(key)` without removing them,
     violating `doc/api.md:72` (*"for one preview connection"*) and allowing a
     single ticket to consume all 32 `ws_clients` slots.
   - Replace the dead per-request `Admission::default()` (`api.rs:374`) with
     shared admission / higher pre-auth concurrency + shorter pre-auth SETUP
     timeout, consume preview tickets on accepted subscriber sessions (after
     rejecting `Role::Publisher`), and return the documented JSON error
     envelope on `400`/`503`.
2. **Non-TLS `api::serve` shutdown hang, WS write timeout, and bounded static reads (`rs/moq-studio/src/api.rs:250-272, 569, 616, 1845`)**:
   - Non-TLS `axum::serve` lacks TLS's 5s graceful-shutdown timeout, allowing a
     stalled HTTP request to block `SIGINT`/`SIGTERM` before
     `engine.shutdown()` flushes recordings and closes the relay.
   - `/api/v1/ws` `socket.send(...)` has no timeout, letting a half-open client
     pin one of 32 `ws_clients` permits indefinitely.
   - `web_file` (`api.rs:1845`) reads arbitrary files into memory with
     `tokio::fs::read` without a size cap or streaming.
   - Add matching graceful-shutdown timeout on non-TLS `api::serve`, bound WS
     sends with a timeout, and cap/stream static web asset reads.
3. **`redact_text` credential leaks (`rs/moq-studio/src/api.rs:1346-1384`)**:
   - Fails to redact URL userinfo (`https://user:pass@relay.example:4443/show`),
     HTTP `Basic <base64>`, punctuated `Bearer:` / `"Bearer"`, and
     percent-encoded `%0A`/`%0D` whitespace after `Bearer`.
   - Extend `redact_text` to cover all four patterns.
4. **Revoked guests injecting sources & re-invite reconciliation (`rs/moq-studio/src/guests.rs:661-663, 671-718`, `rs/moq-studio/src/engine/guests.rs:117-166`)**:
   - `Room::observe` still returns `Some((name, Source::Broadcast))` when
     `participant.removed == true`, letting a revoked guest with an unexpired
     token inject new sources, dirty `show.toml`, and trigger `409 Conflict`
     for producers.
   - Keep tracking `camera`/`screen` presence in `observe`, but return `None`
     whenever `participant.removed` is true.
   - In `Action::Invite` (`engine/guests.rs:146-166`), reconcile/add any
     missing sources for a re-invited guest whose `camera` or `screen` is
     already marked `true` (so a share started while removed is not stranded
     without a source after re-invite when no new announcement arrives).
5. **Guest `Invite`/`Remove` mutating `live_heard` without advancing `show.revision` (`rs/moq-studio/src/engine/guests.rs:154-195`)**:
   - Both `Action::Invite` and `Action::Remove` remove sources from
     `self.doc.live_heard` (projected into `collection.audio[name].heard` on
     WS `"state"` frames) without including `live_heard` changes in
     `durable_changed` (unlike `Program::commit`), leaving WS clients stuck on
     `heard == true`.
   - Include `live_heard` changes in `durable_changed` so `self.changed()`
     advances `show.revision` and pushes a fresh `"state"` frame.
6. **Prompt recovery of failed renewal tracks & exited return feeds, room path check, and sidecar confinement (`rs/moq-studio/src/guests.rs:172-175, 522-525, 1178-1193`, `rs/moq-studio/src/engine/guests.rs:105-110`)**:
   - Reopen unhealthy renewal tracks in `Renewals::sync`, and wake the program
     actor promptly (with a short bounded backoff) whenever a `Feed` task exits
     or a renewal publish fails — using the long `room.expiry / 2` renewal tick
     only as a fallback rather than leaving a guest without show audio for up
     to two hours.
   - Validate `Room::invite` against `self.path.join(...)` rather than
     hardcoded `"guests/{name}/camera.hang"`, and validate `room.guests.toml`
     sidecar confinement against `--web-dir`.
7. **HTTP status classification, WS validation, doc drift, and dead-code pruning**:
   - `api.rs:1906-1911, 1082, 1103`: map server-side I/O / stopped-actor /
     GPU-render errors in `ApiError::guest`, `preview_frame_handler`, and
     `thumbnail` to `500 Internal Server Error` instead of `400 Bad Request`.
   - `api.rs:600-605, 951-953`: deserialize/validate empty object `params`
     (with `deny_unknown_fields`) on WS `"undo"`, `"redo"`, and `"panic"`, and
     eliminate the `"ops"` double-borrow TOCTOU (snapshot once).
   - `doc/api.md:173, 233`: document `409 Conflict` for out-of-range indices
     and include `ops_revision` in the WS `ack` example.
   - Delete dead desktop-era code in `guests.rs` (`LEFT`, `Room.left`,
     `Room::leave`, `carry_removal_file`, `Room::carry_removals_to`,
     `Config::path`, `Room::screens`), split `guests.rs`'s 1,049-line inline
     `mod tests` into `guests/test.rs`, and remove redundant `item_id(&id.to_string())`,
     duplicate `Rejected::StreamActive` arm, and dead space-separated WS
     protocol branch in `api.rs`.

### Verification

- Targeted regression tests for single-use preview tickets, `/api/v1/moq`
  handshake admission bounds & JSON error envelopes, `redact_text` (`userinfo`,
  `Basic`, `Bearer:`, `%0A`/`%0D`), revoked-guest non-injection and re-invite
  source reconciliation for already-online shares, `Invite`/`Remove`
  `live_heard` revision bumps, prompt recovery after `Feed` exit / renewal
  publish failure, `500` error mapping, and `undo`/`redo`/`panic` param
  validation.

Validation: `just ci` passes cleanly (including `render-sw` on Linux).

## Related

- [Replace hand-rolled MoQ WebSocket upgrade with moq-tokio helper](/quest/m1/adopt-moq-tokio-ws-upgrade.md) - future upstream cleanup of `api.rs:275-357`
- [Fix autosave CAS external-deletion bug, shutdown clobber, and MediaRoot exclusions](/quest/m0/autosave-cas-and-persistence-safety.md) - sibling persistence quest
- [Sync guest return audio to ProgramClock, fix Slot generation race, and recover off-air audio](/quest/m0/audio-pipeline-sync-and-isolation.md) - sibling guest return audio quest
- [Add klaw, proptest, and fast-check verification suites for API, egress, store, and web](/quest/m1/api-egress-and-web-verification-proofs.md) - `m1` Guest/WS `klaw` models and full CAS `proptest` matrix
