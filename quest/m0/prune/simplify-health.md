# [S] Simplify Health to local stream health only

## Goal

The Health popover and Health window report local stream health only:
relay/destination connection status, round-trip time, uplink bitrate and packet
loss, encoder status/drops, and stalled or failed sources. Subscribing to
viewer `.echo` telemetry streams and aggregating relay `.stats` viewer counts
are completely removed.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan): ✅ simplify to local health only
and drop `.echo` viewer subscriptions and relay `.stats` aggregation (rejected:
keeping `.stats` viewer count; keeping all). Viewer fleet telemetry belongs in
a relay or web dashboard rather than subscribing to 64 viewer broadcasts inside
the streamer's desktop app.

- Remove `<broadcast>/viewers/<name>.echo` subscription and reader pool,
  relay `.stats` subscription and deduplication, and viewer-echo catalog
  advertisements from `rs/moq-studio/src/health.rs` and `engine.rs`.
- Remove the **Watching** and **Viewers** sections from the Health window and
  popover, and drop `moq-stats` from `rs/moq-studio/Cargo.toml` and root
  `Cargo.toml` if nothing else in the workspace uses it.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
