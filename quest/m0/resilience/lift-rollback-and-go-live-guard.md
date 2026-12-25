# [S] Clean up Engine::lift partial-init leaks and add Controls::go_live panic guard

## Goal

Every early-error return inside `Engine::lift` joins spawned encode threads,
removes registered audio grants from `self.stats.grants`, and stops spawned
background tasks via one RAII `LiftScope` rollback guard, and
`Controls::go_live` resets `self.going` and `probes.starting` via a `Drop`
guard so a panic on the `"go live"` thread cannot permanently lock out
streaming or encoder probes.

Non-goals: adding future-cancellation machinery for `Engine::go_live` or
`Engine::end_stream` (no production caller drops those futures while keeping
the engine alive), multi-relay failover bandwidth allocation (split into
[Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md)),
or adding new stream UI states.

## Plan

Decided 2026-12-25 (maintainer delegated `/quest-plan`, refined in `/quest-review`):
✅ scope this quest tightly to the real partial-init resource leaks in
`Engine::lift` (`air.rs:424-518`) plus a lightweight `Drop` guard on the
`"go live"` thread (rejected: adding `AirTransition` future-cancellation
guards and double-press `end_stream` guards for states production callers do
not hit).

Why this matters:

- Inside `Engine::lift` (`rs/moq-studio/src/engine/air.rs:424-518`), manual
  per-branch cleanup has already drifted across early `?` paths:
  - `publication.announce()` (`air.rs:427`) and `Composed::new()`
    (`air.rs:435`) call `drop(main.end(None))`, discarding `Ended` without
    joining its spawned encode OS threads.
  - `health::Broadcast::follow` (`air.rs:458`) and the `handoff.closed` check
    (`air.rs:510-518`) return early without removing `audio_track` from
    `self.stats.grants` and drop the spawned `forward` / `audio` tasks
    without stopping them cleanly.
- In `Controls::go_live` (`rs/moq-studio/src/controls.rs:649-688`),
  `controls.going` and `probes.starting` are only reset at the bottom of the
  detached `"go live"` OS thread; any panic unwind skips both resets and
  permanently locks out streaming and encoder probes.

Implementation steps:

1. **RAII `LiftScope` rollback (`rs/moq-studio/src/engine/air.rs`)**:
   - Hold partially initialized lift resources (`main: Option<Line>`,
     `audio_track: Option<String>`, `forward_stop`/`forward_task`,
     `audio_stop`/`audio_task` — omitting `Composed`/`forward` if
     [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md)
     has already removed them) inside a local `LiftScope`.
   - On `LiftScope::drop` (any early `?` error before `commit()`), remove
     `audio_track` from `self.stats.grants`, signal/abort spawned helper
     tasks, and join `main.end(None)`'s encode threads cleanly so no encode
     OS thread or grant leaks.
   - Delete the duplicated ad-hoc cleanup branches at `air.rs:424-438`.
2. **RAII `GoingGuard` on the `"go live"` thread (`rs/moq-studio/src/controls.rs`)**:
   - Move resetting `probes.starting = false`, `controls.going = false`, and
     triggering `follow_saved_relays()` into a small `Drop` guard held by the
     `"go live"` thread so both normal returns and unwinds always clear the
     flags in the right order (`probes.starting` before `going`).
3. **Tests**:
   - Add a unit test exercising `LiftScope` rollback on failure before
     `commit()`, verifying `stats.grants` no longer contains `audio_track`,
     spawned tasks stop, and encode threads join cleanly.
   - Add a unit test verifying `GoingGuard` restores `going` and
     `probes.starting` on drop/unwind.

Validation: `just ci` and `just render-sw` pass.

## Related

- [Follow all connected failover relays with Allocator::lowest](/quest/m0/resilience/failover-bandwidth-allocator.md) - sibling `engine/air.rs` quest gated on `pin-moq`
- [Delete viewer-side composition, --watch, and Published scenes](/quest/m0/prune/drop-compose-and-published.md) - trims `Composed`/`forward` inside `air.rs`
