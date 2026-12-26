# [M] Wire moq-studio desktop UI onto rs/moq-compositor and ShowState

## Goal

`moq-studio` adopts `rs/moq-compositor`'s engine and `Sequencer` core behind
`m1`'s lock-free `ArcSwap<UiSnapshot>` actor boundary so a broadcaster keeps the
exact zero-config solo local desktop experience by default while optionally
joining a `moq-lite-07` shared MoQ show namespace (with verified operator auth
refusing public-publish relays) as **Primary** or **Follower**—allowing multiple
`moq-studio` instances (and `moq-compositor ctl`) to edit and switch the same
live show together with per-actor Undo/Redo, preserving auto-saves to the host's
own bound `show.toml` even while Cloud leads without ever overwriting a
co-producer's local show file, keeping local RTMP/WHIP egress, local recording,
and virtual camera fed across planned handoff, and surfacing clear warnings in
the LIVE handoff confirmation whenever local captures, local egress/recording,
or desktop-hosted guest rooms are affected.

Non-goals: adding a web studio UI, reviving per-source local capture publishing
(`publish.rs` / `<show>/in/<node>/<source>` dropped in the 2026-12-10 prune),
re-introducing deleted `MODS` pages or multi-studio filesystem lock/conflict
banners, moving RTMP/WHIP stream keys or guest `room.jwk` signing/mix-minus
onto a cloud compositor (hosted egress and hosted room services stay outside
this milestone per `quest/m0/README.md`), altering solo offline first-launch UX,
or removing `moq-studio --control` AccessKit tests.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` and `/quest-review`):

- ✅ Wire `moq-studio`'s desktop UI onto `rs/moq-compositor` and
  `<show>/ctl/state` as the final child quest of `m2` so Local Studio ↔ Cloud
  Standby and two-Studio multiplayer work end-to-end (rejected: stopping `m2`
  at a headless-only binary without desktop integration).
- ✅ Do NOT revive per-source local capture publishing in `m2`—keep failover and
  handoff scoped to remote MoQ broadcasts/guests and pre-synced `--assets` so
  `m2` stays faithful to the 2026-12-10 prune (rejected: reviving local capture
  publishing inside this quest or adding another `m2` quest for it now).
- ✅ Keep solo local desktop startup zero-server and identical to `m0`/`m1`:
  when no shared show namespace is configured, `moq-studio` runs the embedded
  `Sequencer` and `CompositorRuntime` over an in-process `moq-net` origin with
  zero network setup (no `moq-lite-07` or operator token needed for solo use).
- ✅ Keep the window chrome lean per `AGENTS.md`: no new top-level tabs or
  always-visible multiplayer panels; surface active role (`Primary` / `Follower`
  / `Standby ready`) and `Hand off to cloud` / `Reclaim local GPU` inside the
  existing Go Live / LIVE popover, Settings > Destinations, and `Ctrl+K`
  Command Palette.

### Implementation steps

1. **Share one core between `moq-studio` and `moq-compositor`**:
   - Replace `rs/moq-studio/src/engine.rs`'s duplicated program/audio/ladder
     runtime loop with `rs/moq-compositor`'s `CompositorRuntime`, attaching
     desktop-only layers around it: persisted per-machine `node_id` and
     exclusive `node.lock` (stored in app data beside user settings so a
     second local Studio launch cannot accidentally take over from a running
     Primary, while a restarted desktop matches `wire_source.owner == self.node_id`
     and reopens its cameras/mics/browsers on reclaim), local hardware capture
     (`Sources` with `capture`/`pipewire`), local virtual camera (`vcam`),
     local fMP4 recording, local RTMP/WHIP egress
     ([destinations.md](/quest/m0/destinations.md)), and `ArcSwap<UiSnapshot>`
     publishing for `egui`.
   - Route UI mutations (`Edit`, `Cut`, `Transition`, `Panic`, audio and video
     edits) from the desktop actor command channel into `ShowOp`s, and wire
     **Go live** / **End stream** to host-local `Sequencer::go_live` /
     `Sequencer::end_show`:
     - Off-air (`lifecycle == Offline`, before first Go live and after End
       stream): local edits go through `Sequencer::apply_local` freely, and
       clicking **Go live** again starts a fresh persisted `epoch + 1` with
       `lifecycle = Live`.
     - As **Primary** (`lifecycle == Live`): applied directly via
       `Sequencer::apply_local` (in-process trusted host path, zero network
       round-trip latency for local drags/cuts) and replicated onto
       `<show>/ctl/state` (redacting local private device IDs, host paths, and
       browser URLs per [show-protocol.md](/quest/m2/show-protocol.md)). Clean
       **End stream** or quit calls `Sequencer::end_show()` (`lifecycle =
       Offline`) and drains `<show>/ctl/state` before withdrawing
       `<show>/program` so a Standby disarms cleanly while Studio remains
       editable off-air.
     - As **Follower** (co-producer studio, or returning Primary fenced after
       Standby promotion): published to `<show>/ctl/ops/<actor>/e<epoch>` over
       `moq-lite-07` while the UI subscribes to `<show>/program` and applies
       incoming `<show>/ctl/state` snapshots into `UiSnapshot` cleanly, never
       opening local capture devices for sources owned by another node. Because
       ending a show is host-local only, the LIVE popover in `Follower` mode
       shows **Leave show** (and **Reclaim local GPU** when applicable) rather
       than a remote End stream button; ending a cloud-led show happens by
       reclaiming first or stopping the cloud compositor (`SIGTERM`).
   - **Multiplayer Undo / Redo (`Ctrl+Z` / `Ctrl+Y`)**:
     - Each studio keeps an in-memory per-actor undo/redo stack of its own
       committed edits (matching `m0`'s in-memory undo from
       [simplify-show-storage.md](/quest/m0/prune/simplify-show-storage.md)).
     - Pressing Undo/Redo on either Primary or Follower submits an ordinary
       `ShowOp` reverting only this operator's change when the target entity's
       current value still matches what this operator wrote; if a co-producer
       modified the same property since, refuse cleanly with a non-destructive
       status message rather than silently clobbering their edit.
   - **Show-bound `show.toml` auto-save while Follower (never clobbering a co-producer's file)**:
     - When this Studio first leads a shared show from a local `show.toml` (or
       the user explicitly saves/binds a file for it), record the show binding
       (`state_id` → canonical local `show.toml` path) in per-machine app data.
     - While in `Follower` mode, auto-save incoming `<show>/ctl/state` updates
       back to the open `show.toml` **only** when the active show's `state_id`
       matches that open file's recorded binding (preserving redacted local
       device IDs, host paths, and browser URLs for `owner == self.node_id`),
       so edits made while a cloud compositor leads survive ending the show and
       reopening `show.toml`.
     - When a co-producer opens Studio (which auto-opens their own local
       `my-show.toml`) and enters another host's show namespace + token to join
       as a Follower, `my-show.toml` has no matching `state_id` binding: Studio
       holds the remote show strictly in memory, leaves `my-show.toml` untouched
       on disk, and offers explicit **Save copy…** if they want a separate file.

2. **Continuity & honest warnings for egress, recording, vcam, and guests on handoff**:
   - **Local egress, recording, and virtual camera follow `<show>/program`**:
     - Wire desktop RTMP/WHIP egress ([destinations.md](/quest/m0/destinations.md)),
       local fMP4 recording, and virtual camera output so they read from the
       active `<show>/program` stream (local origin while Primary; relay
       subscription while Follower during a planned handoff). Planned handoff
       keeps all three running seamlessly as long as this desktop remains awake.
   - **Guest rooms (`room.jwk`, renewals, return feeds)**:
     - While the desktop stays awake during a planned handoff, keep guest token
       renewals (`Renewal`) running and keep return-feed video pointed at
       `<show>/program` over the relay. Explicitly treat cloud-side guest room
       key hosting / cloud mix-minus as a known `m2` limit: after a desktop
       crash (or closing the laptop), existing guests remain visible/audible to
       viewers until their current token expires, while return audio and token
       renewals pause until the desktop returns.
   - **Handoff confirmation warnings**:
     - Before executing **Hand off to cloud**, the LIVE popover explicitly warns
       whenever any of these apply: (a) the active scene uses local-only
       captures owned by this machine (which will switch to `safe` /
       `failover_scene` on Standby), (b) locally pushed RTMP/WHIP destinations
       or an active local recording/virtual camera are running (which stay live
       only while this desktop stays awake), or (c) a guest room is active
       (guest return audio and token renewals remain hosted on this desktop).
   - **Returning Primary recovery**:
     - When a returning desktop Primary sees a higher fencing `epoch` on
       `<show>/ctl/state`, enter `Follower` mode automatically and show a
       non-blocking notice in the LIVE popover with one-click
       **Reclaim local GPU** (running the quiesced zero-gap planned handoff from
       [compositor-failover.md](/quest/m2/compositor-failover.md) and reopening
       all host-owned devices matching persisted `self.node_id`).

3. **UI surfaces, auth checks & shots (`rs/moq-studio/src/ui/`, `rs/moq-studio/src/shots.rs`)**:
   - Add an optional Shared Show / Standby section to Settings > Destinations
     (collapsed/secondary when unused) that requires a verified operator
     `<show>/ctl/` grant on a `moq-lite-07` relay—refusing tokenless or
     public-publish relays and clearly stating the operator trust boundary
     (anyone with the `<show>/ctl/` token can switch/toggle declared scenes and
     sources and run `Panic`, but cannot end the show or inject undeclared
     local devices, files, or browser URLs).
   - Add `just shots` views covering Follower mode and the LIVE popover with
     Standby ready, handoff warnings (local sources / RTMP / recording / guests),
     and Reclaim local GPU states, keeping default solo views unchanged.
   - Update `README.md` with shared show namespace flags (`--show` / `--role`),
     `moq-lite-07` relay flag, operator token scoping, multiplayer Undo/Redo,
     and Local ↔ Cloud handoff warnings/limits.

4. **Verification**:
   - End-to-end integration tests over local `moq-relay` (`moq-lite-07`):
     - **Two-Studio multiplayer, Undo, & co-producer file isolation**: Primary
       `moq-studio` + Follower `moq-studio` (launched with its own local
       `my-show.toml` open) connected to one show; Follower switches scenes and
       edits a layer via `<show>/ctl/ops/<actor>/e<epoch>`, Primary's
       `UiSnapshot` and `<show>/program` reflect both; test per-actor `Ctrl+Z`
       succeeding on an unconflicted edit and cleanly refusing without
       clobbering when the other producer edited the same field; assert
       Follower's own `my-show.toml` on disk is **byte-for-byte unchanged**,
       Follower never sees Primary's private browser URLs/device IDs on the
       wire, and Follower cannot inject local displays/files even when spoofing
       Primary's actor name.
     - **End stream → off-air edit → Go live again**: Primary goes live
       (`epoch = 1`, Standby armed), clicks **End stream** (`lifecycle =
       Offline`, Standby disarmed and does not promote), edits a scene locally
       off-air (succeeds via `apply_local` while remote ops are rejected), then
       clicks **Go live** again (`epoch = 2`, `lifecycle = Live`) and streams
       cleanly.
     - **Desktop crash → Standby takeover → Desktop reclaim**: Primary
       `moq-studio` drops abruptly while `moq-compositor --standby` watches;
       Standby promotes to the `safe` scene with remote guest live (preserving
       mute state); Primary restarts with persisted `node_id`, enters `Follower`
       (fenced by higher `epoch`), executes quiesced **Reclaim local GPU**, and
       reopens its own host-owned camera/mic.
     - **Handoff persistence, recording, and egress**: hand off Primary →
       Standby while locally recording and pushing local RTMP/WHIP egress; make
       a scene edit from the desktop as Follower (bound to its own `show.toml`),
       stop the cloud Standby cleanly via `SIGTERM` (Standby publishes
       `lifecycle = Offline` and does not re-promote), and assert (a) the local
       fMP4 recording and egress stayed continuous across the handoff and (b)
       reopening the host's bound `show.toml` preserves both the Follower-mode
       edit and the desktop's redacted local source configs.
     - **Tokenless / public-publish / `moq-lite-06` refusal**: assert enabling
       a shared show on a tokenless relay, a `--auth-public-publish` relay
       covering `<show>/ctl/`, or a default `moq-lite-06` relay is refused
       cleanly in Settings and CLI.
   - Verify existing `moq-studio --control` AccessKit tests and `just shots`
     remain green.

Validation: `just ci` and `just shots` pass.

## Required

- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - provides the lock-free `ArcSwap<UiSnapshot>` and async command boundary that bridges desktop UI edits to `ShowOp`
- [Warm-standby compositor priority failover, fencing, and planned handoff](/quest/m2/compositor-failover.md) - provides failover, fencing, and planned handoff APIs exposed in the desktop UI
- [Studio destinations](/quest/m0/destinations.md) - provides the local RTMP/WHIP egress library that follows `<show>/program` across planned handoffs and triggers the handoff warning
