# m1: after the studio ships

## Goal

The work held until m0 ships: what the redesigned studio gains that no
streaming app has today, and the shortest way in for someone leaving OBS.
Each builds on [Broadcaster UX](/quest/m0/ux/README.md).

## Plan

m1 holds studio work deferred until m0 ships: the runtime performance and
GPU-copy overhaul, Windows browser sandboxing, Studio window self-exclusion,
macOS virtual camera bring-up, and annual Apple signing renewal.

Changed 2026-12-10 (maintainer, /quest-plan): m2 and m3 were retired and
low-value features (viewer-side composition, web studio, phone remote,
markers/clips, private panels, mini controller, pop-out, auto-place, and
per-app capture exclusion) were dropped; see
[Prune Studio to a lean m0](/quest/m0/prune/README.md).

Changed 2026-12-26 (maintainer, /quest-plan): [m2](/quest/m2/README.md) was
revived for the clean-room network-native studio foundation (show state/ops
over `moq-json`, UI-free `rs/moq-compositor` with warm-standby failover, and
desktop adoption).
