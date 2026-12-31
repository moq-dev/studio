# [S] Replace Rust and JS context prose with mechanical CI guards

## Goal

Convert four repository rules out of `AGENTS.md` prose into fast mechanical CI
guards so violations fail `just ci` automatically:

1. **Test feature-matrix compilation (`justfile:57-65`)**: keep the existing
   isolated non-test `cargo check` commands intact (so dev-dependencies cannot
   hide a missing production feature) and add separate `--tests` checks across
   `--no-default-features` and default features so missing
   `#[cfg(feature = "...")]` gates on tests (such as `openh264`) fail in
   `just ci`.
2. **Crate-boundary and default-build system-library guard (`just _check-tooling` / `rs/moq-studio/tests/docs.rs`)**:
   verify from `cargo metadata --locked` (normal dependencies) that
   `moq-egress` never depends on `moq-video`, `moq-audio`, or `wgpu`, that
   `moq-scene` never depends on `axum`, `hyper`, or `moq-egress`, and that
   default-feature `moq-studio`, `moq-scene`, and `moq-egress` pull no
   link-time system codec/capture `-sys` crates (runtime `dlopen` remains
   allowed).
3. **Production `#[cfg(test)]` timer-clamp/sleep ban (`rs/moq-studio/tests/docs.rs`)**:
   scan non-test production source under `rs/*/src/` and fail if a production
   function body uses inline `#[cfg(test)]` or `#[cfg(not(test))]` to clamp or
   substitute durations/timers (`Duration::`, `sleep`, `timeout`, `interval`,
   `clamp`), while continuing to allow dedicated `#[cfg(test)]` test-injection
   builder methods such as `Joining::with_renewal_period`
   (`rs/moq-studio/src/guests.rs:915-919`).
4. **Real-server `contract.ts` completeness (`js/studio/src/contract.ts:206-225`, `rs/moq-studio/src/api/test/contract.rs`, `rs/moq-studio/tests/docs.rs`)**:
   replace `contract.ts`'s hardcoded 13-command `Set` with a dynamic check
   asserting `contract.ts` exercises every WS command sent by
   `js/studio/src/api.ts` (and fails if a new `Mixer` command is only added to
   `src/producer/fake.ts`).

Non-goals: touching `moq/`, changing runtime behavior outside fixing any
missing test `#[cfg(feature = "...")]` gates revealed by `--tests`, or adding
`swole` to `flake.nix` (tracked in
[expose-pinned-swole-in-flake](/quest/m0/expose-pinned-swole-in-flake.md)).

## Plan

Decided 2026-12-31 with the maintainer (`/quest-plan` after the `AGENTS.md` /
context audit, preferring mechanical guards over prose rules): remove all four
rules from `AGENTS.md` / nested `AGENTS.md` prose and enforce them
mechanically in `just ci`, split from the Nix/flake `swole` quest so Rust/JS
guards land without `flake.lock` churn (rejected: keeping these rules as prose
in `rs/AGENTS.md` and `js/studio/AGENTS.md`; bundling with `flake.nix`).

Verified current gaps on `main` (`ed43e542`):

- `justfile:57-65`: `_check-features` checks `moq-studio --features {{ features }}`,
  `moq-studio --no-default-features`, and `moq-scene` without `--tests`.
  Because `just test-rust` compiles tests with all features enabled
  (`justfile:4, 99`), missing `#[cfg(feature = "openh264")]` gates on tests
  pass `just ci` (caught in PR `#638` review).
- `rs/moq-egress` currently has zero `moq-video`/`moq-audio`/`wgpu` deps,
  `rs/moq-scene` has zero `axum`/`hyper`/`moq-egress` deps, and default-feature
  `rs/moq-studio` pulls zero codec/capture `-sys` crates, but nothing prevents
  accidental drift (unlike UI crates in `deny.toml:42`).
- `rs/moq-studio/src/guests.rs:915-919` defines a legitimate `#[cfg(test)]`
  builder method (`Joining::with_renewal_period`, used by `api/test/e2e.rs:108`
  and `api/test/room.rs:317` to inject a test interval cleanly), while no
  production function body currently contains an inline `#[cfg(test)]` /
  `#[cfg(not(test))]` timer clamp or sleep; nothing mechanically prevents a
  regression back to inline clamps.
- `js/studio/src/contract.ts:206-225` asserts `commands` against a hardcoded
  13-element `Set` instead of checking coverage against all WS commands in
  `js/studio/src/api.ts` (`rs/moq-studio/tests/docs.rs:107-149` already parses
  `api.ts` commands).

Implementation steps:

1. **Extend `just _check-features` (`justfile:57-65`)**:
   - Keep the existing non-test `cargo check --locked -p moq-studio --features {{ features }}`,
     `cargo check --locked -p moq-studio --no-default-features`, and
     `cargo check --locked -p moq-scene` commands unchanged so dev-dependencies
     cannot mask missing production feature gates.
   - Add separate test-compilation commands:
     `cargo check --locked -p moq-studio --no-default-features --tests`,
     `cargo check --locked -p moq-studio --tests`, and
     `cargo check --locked -p moq-scene --tests`.
   - Fix any missing `#[cfg(feature = "...")]` gates on tests revealed by those
     checks.
2. **Add crate-boundary, default-build system-lib, and `#[cfg(test)]` timer guards (`rs/moq-studio/tests/docs.rs` or `sh/` in `just _check-tooling`)**:
   - Use `cargo metadata --locked --format-version 1` (or `cargo tree`) on
     normal dependencies (`moq-egress`, `moq-scene`, default `moq-studio`) to
     assert crate boundaries and zero link-time codec/capture `-sys` crates in
     default builds (e.g. `openh264-sys2`, `libva*`, `pipewire*`, `alsa*`,
     `ffmpeg*`, `x264*`, `vpx*`, `opus-sys`). Keep `deny.toml` UI bans as-is,
     and remove the now-redundant default-build system-library bullet from
     `rs/AGENTS.md` in the same PR.
   - Scan non-test production Rust files under `rs/*/src/` (excluding
     `test.rs`/`tests.rs`/`mod test` bodies and top-level `#[cfg(test)]`
     test-helper `fn`/`impl` items such as `Joining::with_renewal_period` at
     `rs/moq-studio/src/guests.rs:915-919`) and fail if any `#[cfg(test)]` or
     `#[cfg(not(test))]` inside a production function body references
     `Duration::`, `sleep`, `timeout`, `interval`, or `clamp`.
3. **Enforce `contract.ts` WS-command completeness (`js/studio/src/contract.ts`, `rs/moq-studio/src/api/test/contract.rs`, `rs/moq-studio/tests/docs.rs`)**:
   - Emit the exercised `commands` array in `contract.ts`'s JSON output and
     assert in `producer_wire_contract` (using the same `api.ts` command set as
     `tests/docs.rs`) that every WS command sent by `js/studio/src/api.ts` is
     exercised against the real server, removing the hardcoded 13-element `Set`
     in `contract.ts:206-225`.
4. **Negative-control verification**:
   - Verify each guard fails when its invariant is broken (removing an
     `openh264` test gate, adding a disallowed dep, inserting a `#[cfg(test)]`
     `Duration::from_secs(1)` clamp in production code, or adding an
     unexercised WS command in `api.ts`), then revert each probe.

Validation: `just ci` passes (including `render-sw` on Linux) and all four
mechanical guards fail on negative controls.

## Related

- [Expose pinned swole CLI in flake.nix for benchmark runs](/quest/m0/expose-pinned-swole-in-flake.md) - sibling tooling quest from the same context audit
