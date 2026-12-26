# [M] Wire moq-studio desktop UI onto rs/moq-compositor and ShowState

## Goal

`moq-studio` adopts `rs/moq-compositor`'s engine and `Sequencer` core behind
`m1`'s lock-free `ArcSwap<UiSnapshot>` actor boundary so a broadcaster keeps the
exact zero-config solo local desktop experience by default while optionally
joining a shared MoQ show namespace as **Primary** or **Follower**—allowing
multiple `moq-studio` instances (and `moq-compositor ctl`) to edit and switch
the same live show together, backing a local desktop stream with a headless
`moq-compositor --standby` edge compositor, and handing off or reclaiming active
compositing from the existing LIVE popover and Command Palette (`Ctrl+K`).

Non-goals: adding a web studio UI, re-introducing deleted `MODS` pages or
multi-studio filesystem lock/conflict banners, altering solo offline first-launch
UX, or removing `moq-studio --control` AccessKit tests.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan`):

- ✅ Wire `moq-studio`'s desktop UI onto `rs/moq-compositor` and `<show>/state`
  as the final child quest of `m2` so Local Studio ↔ Cloud Standby and
  two-Studio multiplayer work end-to-end (rejected: stopping `m2` at a
  headless-only binary without desktop integration).
- ✅ Keep solo local desktop startup zero-server and identical to `m0`/`m1`:
  when no shared show namespace is configured, `moq-studio` runs the embedded
  `Sequencer` and `CompositorRuntime` over an in-process `moq-net` origin with
  zero network setup.
- ✅ Keep the window chrome lean per `AGENTS.md`: no new top-level tabs or
  always-visible multiplayer panels; surface active role (`Primary` / `Follower`
  / `Standby ready`) and `Hand off to cloud` / `Reclaim local GPU` inside the
  existing Go Live / LIVE popover, Settings > Destinations, and `Ctrl+K`
  Command Palette.

### Implementation steps

1. **Share one core between `moq-studio` and `moq-compositor`**:
   - Replace `rs/moq-studio/src/engine.rs`'s duplicated program/audio/ladder
     runtime loop with `rs/moq-compositor`'s `CompositorRuntime`, attaching
     desktop-only layers around it: local hardware capture (`Sources` with
     `capture`/`pipewire`), local virtual camera (`vcam`), local fMP4 recording,
     and `ArcSwap<UiSnapshot>` publishing for `egui`.
   - Route UI mutations (`Edit`, `Cut`, `Transition`, `Panic`, audio changes)
     from the desktop actor command channel into `ShowOp`s:
     - As **Primary**: applied directly via the embedded `Sequencer` (zero
       network round-trip latency for local drags and cuts) and replicated onto
       `<show>/state`.
     - As **Follower** (co-producer studio, or returning Primary fenced after
       Standby promotion): published to `<show>/ops/<actor>` over MoQ while the
       UI renders `<show>/program` and applies incoming `<show>/state` snapshots
       into `UiSnapshot` cleanly.
   - Local `show.toml` persistence stays a clean name-keyed atomic save on the
     Primary (with optional explicit export on Followers), never reviving
     `.moq-studio.lock`, `show.history.toml`, or disk conflict banners.

2. **Local capture publishing for failover readiness**:
   - When paired with a standby compositor on a show namespace, allow marking
     local captures (or opting in under Settings > Destinations) to publish
     directly to `<show>/in/<node>/<source>` so a promoted Standby can still
     composite any still-reachable node inputs while dropping dead host inputs
     via the `safe` scene transition.
   - When a returning desktop Primary sees a higher fencing `epoch` on
     `<show>/state`, enter `Follower` mode automatically and show a non-blocking
     status notice in the LIVE popover with a one-click **Reclaim local GPU**
     action (which runs the zero-gap planned handoff from
     [compositor-failover.md](/quest/m2/compositor-failover.md)).

3. **UI surfaces & shots (`rs/moq-studio/src/ui/`, `rs/moq-studio/src/shots.rs`)**:
   - Add an optional Show Namespace / Standby status block to Settings >
     Destinations (collapsed/secondary when unused) and active-role / handoff
     actions to the LIVE popover and `Ctrl+K` palette.
   - Add `just shots` views covering Follower mode and the LIVE popover with
     Standby ready / Reclaim local GPU states, keeping default solo views
     visually unchanged.
   - Update `README.md` with shared show namespace flags (`--show` / `--role`),
     multiplayer editing, and Local ↔ Cloud handoff behavior.

4. **Verification**:
   - End-to-end integration tests over local `moq-relay`:
     - **Two-Studio multiplayer**: Primary `moq-studio` + Follower `moq-studio`
       connected to one show; Follower switches scenes and edits a layer via
       `<show>/ops`, Primary's `UiSnapshot` and `<show>/program` reflect both
       changes with zero lock contention.
     - **Desktop crash → Standby takeover → Desktop reclaim**: Primary
       `moq-studio` drops abruptly while `moq-compositor --standby` watches;
       Standby promotes to the `safe` scene with remote guest live; Primary
       restarts, enters `Follower` (fenced by higher `epoch`), and executes
       planned **Reclaim local GPU** back to active cost `0`.
   - Verify existing `moq-studio --control` AccessKit tests and `just shots`
     remain green.

Validation: `just ci` and `just shots` pass.

## Required

- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - provides the lock-free `ArcSwap<UiSnapshot>` and async command boundary that bridges desktop UI edits to `ShowOp`
- [Warm-standby compositor priority failover, fencing, and planned handoff](/quest/m2/compositor-failover.md) - provides failover, fencing, and planned handoff APIs exposed in the desktop UI
