# [S] Replace hand-rolled MoQ WebSocket upgrade with moq-tokio helper

## Goal

Advance the `moq/` submodule once
[moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068) lands and
delete the ~80 lines of hand-rolled HTTP/1.1 WebSocket upgrade validation,
`Sec-WebSocket-Accept` response building, `request_url`, and qmux/MoQ ALPN
subprotocol negotiation in `rs/moq-studio/src/api.rs:275-357`, replacing them
with `moq_tokio::websocket`'s canonical upgrade helper while preserving
`moq_handler` (`api.rs:359-447`).

Non-goals: changing `/api/v1/moq`'s ticket auth, query-string rejection,
read-only `Grant` policy, handshake semaphore bounds, or WebSocket control
protocol at `/api/v1/ws`.

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the 24-hour PR
audit): file upstream
[moq-dev/moq#15068](https://github.com/moq-dev/moq/issues/15068) for HTTP/1.1
WebSocket-to-MoQ upgrade and subprotocol negotiation in `moq-tokio` and track
adoption here so `moq-studio` stays in lockstep with `moq`'s QMux/ALPN rules
(rejected: filing the upstream issue without a Studio follow-up quest; keeping
the duplicated ~80-line upgrade helpers local to `moq-studio/src/api.rs`).

Implementation steps (once `## Waiting` clears):

1. **Bump `moq/` via `just upgrade-moq`** after `moq-dev/moq#15068` merges to
   `moq`'s `main`.
2. **Replace `moq_handler` handshake helpers (`rs/moq-studio/src/api.rs:275-357`)**:
   - Delete `upgrade_key`, `request_url`, `switching_protocols`,
     `supported_subprotocols`, and `negotiate_subprotocol`
     (`rs/moq-studio/src/api.rs:275-357`).
   - Delegate HTTP/1.1 upgrade validation, subprotocol selection, and 101
     response construction in `moq_handler` (`api.rs:359-447`) to
     `moq_tokio::websocket`'s upstream helper while preserving query-string
     rejection (`request.uri().query().is_some()` -> `400`, preventing
     `/api/v1/moq?token=...` credential URLs even if the upstream helper allows
     query strings), `MAX_MOQ_HANDSHAKES`, `MAX_WS_CLIENTS`, SETUP ticket
     validation, publisher rejection, and read-only `Grant` enforcement.
3. **Prune any now-unused direct dependencies (`rs/moq-studio/Cargo.toml`)**:
   - Remove `tokio-tungstenite` or `qmux` direct dependencies from
     `rs/moq-studio/Cargo.toml` if nothing else in `moq-studio` uses them
     directly.

Validation: `just ci` passes (including `render-sw` on Linux), including all `/api/v1/moq`
authentication, query-string rejection, subprotocol, and playback tests.

## Waiting

- moq-dev/moq: [Expose HTTP/1.1 WebSocket upgrade and subprotocol negotiation in moq-tokio](https://github.com/moq-dev/moq/issues/15068) lands on moq's `main`. Check that `#15068` is closed and `moq_tokio::websocket` exposes an HTTP upgrade and subprotocol negotiation helper.
