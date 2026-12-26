# [M] Extract UI-free rs/moq-compositor crate, headless binary, and semantic ctl CLI

## Goal

A new UI-free workspace crate `rs/moq-compositor` extracts the post-`m1`
headless compositor runtime library and provides a `moq-compositor` binary
(zero `egui`, `eframe`, or `winit` dependencies) that runs `moq-scene`,
`moq-audio`, UTC-clocked `moq-video` encoding, and the embedded `Sequencer`
against a `moq-lite-07` relay with verified operator auth (rejecting relays
where an unauthenticated session can access `<show>/ctl/`)—holding an exclusive
lock on its persisted per-machine `node_id` and monotonic `epoch`, publishing
`<show>/ctl/state`, `<show>/ctl/leader/<node_id>/e<epoch>`, and `<show>/program`
under deterministic per-show identities, and publishing `lifecycle = Offline`
before withdrawing on clean exit—alongside a semantic `moq-compositor ctl`
subcommand (`state`, `cut`, `transition`, `patch`, `audio`, `panic`, `apply`,
`handoff`) while keeping `moq-studio --control` (AccessKit) intact for GUI and
E2E testing.

Non-goals: wiring `moq-studio`'s desktop UI onto `rs/moq-compositor` (owned by
[studio-namespace-adoption.md](/quest/m2/studio-namespace-adoption.md)),
implementing warm-standby failover (owned by
[compositor-failover.md](/quest/m2/compositor-failover.md)), replacing
`moq-studio --control`, reactive `vars` CLI flags, or bundling CEF/local desktop
capture into the headless binary's default build.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan` and `/quest-review`):

- ✅ Create a dedicated UI-free workspace crate `rs/moq-compositor` (shared
  runtime library + headless binary) extracted after `m1`'s actor refactor
  instead of adding a `[[bin]]` inside `rs/moq-scene` or a mode flag inside
  `rs/moq-studio` (rejected: extracting the old `Mutex<State>` engine; pulling
  `moq-tokio`/CLI deps into `rs/moq-scene`; forcing cloud/edge builds to
  compile `egui`/`eframe`/`winit`).
- ✅ Keep `moq-studio --control` (AccessKit) strictly for GUI/E2E tests and
  introduce the semantic MoQ ops CLI (`moq-compositor ctl`) alongside it
  (rejected: removing AccessKit `--control` immediately).

### Architecture & implementation steps

1. **Workspace crate `rs/moq-compositor` (`Cargo.toml`, `rs/moq-compositor/Cargo.toml`)**:
   - Add `rs/moq-compositor` to root workspace `members`.
   - Follow `AGENTS.md`: default features skip system-library features
     (`capture`, `pipewire`, `vaapi`, `openh264`, `cef`); expose `nvidia`,
     `vaapi`, `openh264`, `capture`, and `pipewire` forwarding features so cloud
     builds choose their exact encoder backend without GUI dependencies.
   - Keep zero dependency on `egui`, `eframe`, `winit`, `arboard`, `rfd`,
     `keyring-core`, or `global-hotkey`.

2. **Reusable compositor runtime library (`rs/moq-compositor/src/lib.rs`)**:
   - Extract the UI-free actor pipeline built in
     [engine-actor-and-output-ring.md](/quest/m1/perf/engine-actor-and-output-ring.md)
     (`Gpu`, program actor loop on `moq_mux::Clock`, `OutputRing`, `bus::Driver`
     audio loop with `Clock::Host`, simulcast `Ladder` / `Gate` bandwidth
     allocation, and `moq_net` origin wiring) behind a clean `CompositorRuntime`
     consumed by both `moq-compositor` and `moq-studio`.
   - **Transport & relay auth verification**:
     - Offer and require `moq-lite-07` (`moq-lite-07-wip`, matching
       `rs/moq-studio/src/guests.rs`) on every compositor-to-relay and
       `ctl`-to-relay connection for shared shows so route identities and epochs
       actually traverse the wire; fail loudly if the relay negotiates an older
       version.
     - Require non-empty operator credentials and verify the actual
       `moq_net::auth::Grant` returned by the relay
       (`moq_net::auth::Handle::grant()`) covers publish + subscribe under
       `<show>/ctl/` (instead of attempting to inspect JWT claims client-side
       without the relay's key).
     - On `run`, `--standby`, and shared-show host/follower connect, also run a
       one-shot unauthenticated probe session against the relay and fail loudly
       if an unauthenticated session is granted publish or subscribe access
       covering `<show>/ctl/` (catching tokenless `/anon` relays and relays
       configured with `--auth-public-publish` / `--auth-public-subscribe`
       covering `<show>/ctl/`; document the relay `--listen-version` and auth
       requirements in `README.md`).
   - **Exclusive `node.lock`, persisted `node_id`, & instant self-takeover**:
     - Persist a randomly generated unique `node_id` (128-bit random hex, never
       the hostname) and the highest locally used `epoch` atomically (write +
       `fsync`) in `--state-dir` (`node.toml`).
     - Acquire and hold an exclusive OS file lock on `--state-dir/node.lock`
       for the lifetime of a running Primary; if another process on this machine
       already holds `node.lock`, fail cleanly instead of taking over from the
       live local process.
     - Once `node.lock` is held, probe announced routes under
       `<show>/ctl/leader/` (no `<show>/ctl/state` subscription required):
       - If no `<show>/ctl/leader/*` route is announced, or the highest
         announced route matches `self.node_id` with `epoch <= persisted_epoch`
         (this node's own killed session lingering through the relay's 10 s QUIC
         idle timeout, even when zero Followers or Standbys subscribed to
         `<show>/ctl/state`), immediately call `Sequencer::go_live` at
         `epoch = max(persisted_epoch, observed_epoch) + 1`, persist `epoch`
         before announcing, and announce `<show>/ctl/state`
         (`RouteOptions::with_identity(state_id, epoch)`) and
         `<show>/ctl/leader/<node_id>/e<epoch>`.
       - If any announced `<show>/ctl/leader/*` route belongs to a different
         `node_id` (or carries `epoch > persisted_epoch`), subscribe to
         `<show>/ctl/state` (served live by that leader): if
         `lifecycle == Live`, refuse to start a competing Primary (require
         `--standby`, Follower mode, or planned handoff); if
         `lifecycle == Offline`, start cleanly at
         `max(persisted_epoch, observed_epoch) + 1`.
     - Announce `<show>/program` via `RouteOptions::with_identity(program_id, epoch)`
       using per-epoch track names (`v-e{epoch}.*`, `a-e{epoch}.*`) and
       `moq_mux::catalog::Config::default().with_catalog(seeded)` seeded with
       `ShowState.clock_origin` (flooring initial catalog timestamp strictly
       past `last_catalog_ts + 1` and media PTS past `last_program_pts + frame_period`).
   - **Host-ownership guard on sources**:
     - Only open local capture (`Camera`, `Display`, `Window`, `Picked*`,
       `Microphone`, `SystemAudio`) or `Browser` sources when
       `wire_source.owner == self.node_id`; never open this machine's default
       device for a source owned by another node.
     - Validate static file sources (`Image`, `Media`) strictly under the
       configured `--assets` / show directory (no `..` escape, matching
       `sha256` when specified).
   - **Clean shutdown**:
     - On `SIGINT`/`SIGTERM` (host-local shutdown), invoke
       `Sequencer::end_show()` (publishing `lifecycle = Offline` on
       `<show>/ctl/state`) and drain it to the relay *before* withdrawing
       `<show>/program` and `<show>/ctl/leader/*`, releasing `node.lock`, and
       closing the session so a Standby watching the show disarms cleanly and
       never promotes after an intentional stop.

3. **Headless binary & semantic `ctl` CLI (`rs/moq-compositor/src/main.rs`, `ctl.rs`)**:
   - `moq-compositor run <show.toml> --connect <relay-url> --connect-token <token> --show <prefix> [--failover <url>...] [--state-dir <dir>] [--assets <dir>]`
     connects over `moq-lite-07`, persists/advances `epoch`, runs the compositor
     and embedded `Sequencer`, and publishes `<show>/ctl/state` and
     `<show>/program`.
   - `moq-compositor ctl --connect <relay-url> --connect-token <token> --show <prefix> [--actor <name>] <subcommand>`
     connects over `moq-lite-07`, reads `<show>/ctl/state` to discover the
     active `epoch` and initialize op ID to `acks[actor].last_id + 1` (defaulting
     `--actor` to a unique per-run `ctl-<random>` ID so concurrent CLI processes
     never collide), and opens `<show>/ctl/ops/<actor>/e<epoch>`:
     - `state` (prints current `ShowState` JSON, with `--watch` streaming updates)
     - `cut <scene>`, `transition <scene> [--kind fade|slide|wipe] [--duration 300ms]`
     - `panic`
     - `layer patch <id> ...`, `audio set <source> --gain ... --muted ...`
     - `apply <show.toml>` (hot-reloads allowed remote edits via structural diff)
     - (No remote `end` subcommand: ending a broadcast and disarming Standby is
       host-local only via `SIGINT`/`SIGTERM` or UI **End stream**.)
   - Update `justfile` (`just check` / `just test`) and `README.md` with
     `moq-compositor` usage, `moq-lite-07` relay requirement, operator token
     scoping (`<show>/ctl/` vs viewer `<show>/program`), and feature matrix.

4. **Verification**:
   - Integration tests against an in-process `moq-relay` (`moq-relay/test-support`)
     with synthetic MoQ broadcast inputs and software Vulkan/OpenH264:
     - Boot `moq-compositor run` with zero window/display server; run two
       sequential `moq-compositor ctl --actor ops-1` commands AND two concurrent
       default-actor `ctl` commands (`cut`, `layer patch`, `audio set`); verify
       every op executes with zero duplicate drops, `ShowState.acks` shrinks
       back to empty once the one-shot `ctl` runs exit, and `<show>/program`
       delivers continuous UTC video/audio.
     - **Solo abrupt-kill restart takeover (no subscribers)**: with ZERO
       Followers or Standbys subscribed to `<show>/ctl/state`, abruptly
       kill/drop Primary's transport without sending CLOSE (leaving its dead
       route live on the relay during the 10 s idle timeout), restart
       `moq-compositor run` with the same `--state-dir` within 2 s, and assert
       it recognizes `<show>/ctl/leader/<self.node_id>/e1` without waiting out
       the 10 s timeout, immediately takes over at `epoch = 2`, supersedes the
       dead session, and ignores lingering epoch-1 ops.
     - **Same-machine duplicate launch & foreign-leader conflict guards**:
       (a) starting a second `moq-compositor run` with the *same* `--state-dir`
       while the first is running fails cleanly on `node.lock` without taking
       over; (b) starting a second `moq-compositor run` with a different
       `--state-dir` while a live leader exists refuses cleanly.
     - **Version, tokenless, & public-publish relay refusal**: assert
       connecting to a default `moq-lite-06` relay, a tokenless/public relay,
       or a relay with `--auth-public-publish` covering `<show>/ctl/` (even
       when presenting a valid operator token) is refused loudly.
   - Assert via `cargo tree -p moq-compositor` (or workspace check) that no
     `egui`/`eframe`/`winit` crate appears in `moq-compositor`'s dependency graph.

Validation: `just ci` passes.

## Required

- [Show wire protocol and embedded sequencer](/quest/m2/show-protocol.md) - provides `ShowState`, `ShowOp`, deterministic show identities, and `Sequencer` hosted by `moq-compositor`
- [Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md) - ensures `<show>/program` video and audio share one UTC timeline across compositors
- [Decouple Engine state into actor, ArcSwap snapshot, and output ring](/quest/m1/perf/engine-actor-and-output-ring.md) - establishes the lock-free actor runtime and `OutputRing` that `rs/moq-compositor` extracts instead of the legacy `Mutex<State>` engine

## Related

- [Studio runtime performance (m1)](/quest/m1/perf/README.md) - remaining `m1` export/import optimizations apply directly inside the shared compositor runtime
