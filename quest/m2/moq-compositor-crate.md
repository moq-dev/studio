# [M] Extract UI-free rs/moq-compositor crate, headless binary, and semantic ctl CLI

## Goal

A new UI-free workspace crate `rs/moq-compositor` provides a reusable headless
compositor runtime library and a `moq-compositor` binary (zero `egui`, `eframe`,
or `winit` dependencies) that runs `moq-scene`, `moq-audio`, UTC-clocked
`moq-video` encoding, and the embedded `Sequencer` against a MoQ relay—subscribing
to `<show>/in/*` broadcasts and `<show>/ops/*`, publishing `<show>/state` and
`<show>/program`—alongside a semantic `moq-compositor ctl` subcommand that
drives any live show over MoQ (`state`, `cut`, `transition`, `patch`, `var`,
`panic`, `handoff`) while keeping `moq-studio --control` (AccessKit) intact for
GUI and E2E testing.

Non-goals: wiring `moq-studio`'s desktop UI onto `rs/moq-compositor` (owned by
[studio-namespace-adoption.md](/quest/m2/studio-namespace-adoption.md)),
implementing warm-standby failover (owned by
[compositor-failover.md](/quest/m2/compositor-failover.md)), replacing
`moq-studio --control`, or adding local desktop capture/CEF to the headless
binary's default build.

## Plan

Decided 2026-12-26 (maintainer, `/quest-plan`):

- ✅ Create a dedicated UI-free workspace crate `rs/moq-compositor` (shared
  runtime library + headless binary) instead of adding a `[[bin]]` inside
  `rs/moq-scene` or a mode flag inside `rs/moq-studio` (rejected: pulling
  `moq-tokio`/CLI deps into `rs/moq-scene`; forcing cloud/edge container builds
  to compile `egui`/`eframe`/`winit`).
- ✅ Keep `moq-studio --control` (AccessKit) strictly for GUI/E2E tests and
  introduce the semantic MoQ ops CLI (`moq-compositor ctl`) alongside it
  (rejected: removing AccessKit `--control` immediately, which would break
  existing GUI control tests).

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
   - Encapsulate the UI-free headless pipeline currently entangled in
     `rs/moq-studio/src/engine.rs` (`Gpu`, program tick loop on `moq_mux::Clock`,
     `bus::Driver` audio loop with `Clock::Host`, simulcast `Ladder` / `Gate`
     bandwidth allocation, and `moq_net` origin wiring) behind a clean
     `CompositorRuntime` actor that consumes `ShowState` updates and publishes
     `<show>/program` (landscape, portrait, or dual format).
   - Subscribe to `<show>/ops/*` via the `Sequencer` from
     [show-protocol.md](/quest/m2/show-protocol.md), reconcile `ShowState`
     changes into `moq_scene::Sources` + `Compositor` on the program tick, and
     apply `LiveTransition` directly from `started_wall_us` on `moq_mux::Clock`
     so transitions run deterministically on UTC wall time.
   - Support declarative MoQ input paths (`Source::Broadcast { path }`) resolved
     relative to the show's relay namespace (`<show>/in/...`), plus static files
     relative to `show.toml` for local/container deployments.

3. **Headless binary & semantic `ctl` CLI (`rs/moq-compositor/src/main.rs`, `ctl.rs`)**:
   - `moq-compositor run <show.toml> --connect <relay-url> --show <prefix>`
     starts as Primary (publishing `<show>/program` at `RouteOptions::with_cost(0)`
     and `<show>/state` at `epoch = 1`), initializes `<show>/state` from
     `show.toml`, runs the compositor and embedded `Sequencer`, and publishes
     `<show>/program` until `SIGINT`/`SIGTERM` (draining tracks and relay
     sessions cleanly on exit).
   - `moq-compositor ctl --connect <relay-url> --show <prefix> [--actor <name>] <subcommand>`
     speaks pure MoQ (`<show>/state` + `<show>/ops/<actor>`):
     - `state` (prints current `ShowState` JSON, with `--watch` streaming updates)
     - `cut <scene>`, `transition <scene> [--kind fade|slide|wipe] [--duration 300ms]`
     - `panic`
     - `layer patch <id> ...`, `audio set <source> --gain ... --muted ...`
     - `var set <key> <json>`
     - `apply <show.toml>` (hot-reloads declarative scene file edits via structural diff)
   - Update `justfile` (`just check` / `just test`) and `README.md` with
     `moq-compositor` usage and feature matrix.

4. **Verification**:
   - Integration test against an in-process `moq-relay` (`moq-relay/test-support`)
     with synthetic MoQ broadcast inputs and software Vulkan/OpenH264:
     - Boot `moq-compositor run` with zero window/display server.
     - Connect two concurrent `moq-compositor ctl` clients; issue `cut`,
       `layer patch`, `var set`, and `apply` commands; verify `<show>/state`
       convergence and verify a subscriber reading `<show>/program` receives
       continuous video and Opus audio on UTC-aligned `moq_mux::Clock`.
   - Assert via `cargo tree -p moq-compositor` (or workspace lint/check) that no
     `egui`/`eframe`/`winit` crate appears in `moq-compositor`'s dependency graph.

Validation: `just ci` passes.

## Required

- [Show wire protocol and embedded sequencer](/quest/m2/show-protocol.md) - provides `ShowState`, `ShowOp`, and `Sequencer` hosted by `moq-compositor`
- [Unify program video and audio timestamps onto moq_mux::Clock via Clock::Host](/quest/m0/media-quality/program-clock-unification.md) - ensures `<show>/program` video and audio share one UTC timeline across headless and desktop compositors

## Related

- [Prune Studio to a lean m0](/quest/m0/prune/README.md) - shrinks `moq-scene` and `engine.rs` before extracting shared compositor runtime plumbing
- [Studio runtime performance (m1)](/quest/m1/perf/README.md) - `OutputRing` and single-submit export optimizations carry directly into the shared runtime
