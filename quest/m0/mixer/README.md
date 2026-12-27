# Headless MoQ Studio mixer daemon

## Goal

`rs/moq-studio` runs as a lean, single-show headless GPU mixer daemon: an
actor-owned `Engine` compositing scenes on `moq_mux::Clock`, publishing
simulcast H.264 + Opus to a MoQ relay (with per-guest mix-minus return feeds),
pushing RTMP/RTMPS/WHIP via `moq-egress` (Opus and AAC), recording
single-program crash-safe fMP4, and exposing an authenticated HTTP + WebSocket
JSON control plane (optionally serving the static Web UI).

Non-goals: multi-tenant multi-show processes, native desktop windows (`egui`),
OS capture backends, virtual cameras, dual-format (`portrait = true`), or
failover relays.

## Plan

Build the headless actor engine first, then layer the core HTTP/WS control
plane on top of it, and finally wire guest room management + mix-minus and
egress/recording in parallel (each registering its own HTTP routes and
`StateSnapshot` fields on the shared API router).
