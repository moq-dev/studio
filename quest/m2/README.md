# m2: broadcast superpowers OBS cannot match

## Goal

Deliver the major post-`m1` architectural leaps in [VISION.md](/VISION.md) that
turn MoQ Studio into a broadcast studio impossible to replicate in a traditional
desktop mixer:

1. **Simultaneous multi-format compositing (16:9 + 9:16):** compose landscape
   and portrait programs concurrently from shared live sources, with coherent
   layout/crop ergonomics in `show.toml` and `js/studio`, and independent MoQ
   and `moq-egress` routing per format.
2. **Client-side WebGPU/WebCodecs stage rendering (`wasm32` `moq-scene` core):**
   extract a `wasm32`-checked scene and WGSL shader core from `rs/moq-scene` so
   `js/studio` composites interactive drags, crops, and filters at native
   display frame rate directly in the browser while headless `moq-studio` stays
   authoritative for live program output.
3. **Full multi-relay source and guest failover:** extend
   [m1's active-active program publication](/quest/m1/multi-relay-failover.md)
   to cover redundant remote source subscriptions and room/guest failover.

## Plan

Settled 2027-01-01 with the maintainer (backlog vision audit `/quest-plan`):
✅ record `m2`'s headline superpowers here without prematurely writing
under-designed child quests — run `/quest-brainstorm` on each superpower before
scoping concrete child quests once `m0` and `m1` foundations settle (rejected:
writing speculative `m2` child quests before architectural brainstorm; leaving
`VISION.md`'s post-`m0` bets untracked in `quest/`).

## Related

- [m1](/quest/m1/README.md) - GPU performance, telemetry, control plane, cloud container packaging, and active-active multi-relay program publication
