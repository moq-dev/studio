# Multiplayer and AI co-director control plane (m1)

## Goal

Make `moq-studio`'s `/api/v1` HTTP and WebSocket control plane genuinely
first-class for multiple concurrent human producers, scripts, and autonomous AI
co-directors (`VISION.md`): atomic multi-op batch edits, machine-readable
OpenAPI schema discovery, and conflict-safe CAS + actor-attributed linear undo.

Non-goals: multi-tenant RBAC/user accounts, CRDT/selective out-of-order undo
that breaks `moq-scene::History` linearity, or privileged non-API side-channels
for `js/studio`.
