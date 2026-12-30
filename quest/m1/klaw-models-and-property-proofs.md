# [M] Prove core state machines with klaw and scene/wire invariants with proptest

## Goal

Bring `moq-dev/moq`'s mechanical verification bar to `studio`: prove core
lifecycle state machines exhaustively with `klaw` and verify scene graph, undo
history projection, geometry, and untrusted wire/TOML/redaction invariants with
`proptest` so agents can refactor boldly without silent state-machine, math, or
secret-leak regressions.

Non-goals: introducing `Verus` or `Kani` toolchains into `flake.nix`, adding
production dependencies (both `klaw` and `proptest` stay `[dev-dependencies]`),
or duplicating existing `js/studio/src/producer/geometry.test.ts` `fast-check`
properties.

## Plan

Decided 2026-12-29 and sequenced into `m1` on 2026-12-30 with the maintainer
(`/quest-plan`):

- **Mechanical proof over ad-hoc tests (in `m1`):** ✅ adopt `klaw` (`0.7.0`,
  matching `moq/Cargo.toml:119`) and `proptest` (`1.12.0`, matching
  `moq/Cargo.toml:205`) as workspace dev-dependencies to exhaustively model
  core state machines and property-test scene/edit/wire invariants, scheduled
  in `m1` after `m0`'s behavioral fixes land so it does not gate `m0` behind
  five `## Required` quests (rejected: gating `m0` on the full `klaw`/`proptest`
  rollout).

Implementation steps:

1. **Wire workspace `klaw` and `proptest` (`Cargo.toml`, `rs/*/Cargo.toml`)**:
   - Add `klaw = "0.7.0"` and `proptest = { version = "1.12.0",
     default-features = false, features = ["std"] }` to root `Cargo.toml`
     `[workspace.dependencies]` (exact versions already vetted in `moq/`).
   - Add `[profile.dev.package.klaw] opt-level = 3` in root `Cargo.toml`
     (matching `moq/Cargo.toml:351`) so exhaustive state searches stay fast in
     `just ci`.
2. **Exhaustive `klaw` models for core state machines (`rs/moq-studio`, `rs/moq-egress`)**:
   - **`LiveController` + outputs/recording (`rs/moq-studio/src/engine/live/test.rs`)**:
     replace the hand-rolled `VecDeque`/`HashSet` BFS (`live/test.rs:256-323`)
     with a `klaw` model covering `LiveController` together with modeled
     outputs, recording lifecycle, pending `GoLive`-during-`Ending`, and
     terminal error retention — asserting resource ownership, no leaked
     openers, no phantom `Session::Local` encoder on total destination failure,
     `State::Connecting` never reporting `LiveState::Live`, and clean drain on
     `Shutdown`.
   - **`moq-egress` `Destination` lifecycle (`rs/moq-egress/src/destination.rs` or `tests/`)**:
     model `Pending`/`Connecting`/`Live`/`Retrying`/`Failed`/`Ended`
     transitions, mid-session `Update::Catalog` rendition changes, stall
     detection, and bounded `proven` secret-hash retention.
   - **Guest lifecycle & renewal (`rs/moq-studio/src/guests.rs`)**: model
     invite, join, remove, reinvite, and renewal generation monotonicity so a
     revoked guest can never regain placement or renewal and every renewal
     fires at `room.expiry / 2` on `kio::clock::Manual`.
   - **Audio mix switching (`rs/moq-studio/src/mix.rs`)**: model `Pick` /
     `Follow` across arbitrary pick interleavings, consumer lag, and bus
     shutdown — proving no block position is ever repeated and an unstalled
     follower never drops a block.
3. **`proptest` invariants & adversarial input suites (`rs/moq-scene`, `rs/moq-studio`)**:
   - **Scene & edit algebra (`rs/moq-scene`)**:
     - `Draft` / `Edit::inverse`: for arbitrary valid edit sequences (scene
       insert/rename/move/delete, item add/patch/move/delete, source PUT/delete,
       audio/show/transition changes), `apply(edit)` then
       `apply(edit.inverse())` restores the exact prior `Collection` and
       `History` undo/redo stays consistent.
     - `History::without_placements` (`rs/moq-scene/src/edit/project.rs`):
       independent oracle test proving that replaying undo/redo through the
       projected history produces the exact same placements and audio routes as
       replaying the unprojected history and stripping excluded sources at each
       step.
     - Geometry & value invariants: `Crop::then` and `Crop::covering` always
       satisfy finite non-negative edges with `left + right < 1.0` and
       `top + bottom < 1.0` without panicking; `Item::resize` never produces
       non-finite dimensions; `AssetPath` / `BroadcastPath` reject traversal,
       absolute, scheme, and control-character inputs across random strings.
     - Malformed-input fuzz property: arbitrary strings/TOML into
       `Collection::from_toml` never panic.
   - **Control API & redaction (`rs/moq-studio`)**:
     - Arbitrary/adversarial JSON payloads into HTTP patch/create types and WS
       command decoders never panic, and rejected requests always produce a
       valid structured `{ error: { code, message } }` envelope containing none
       of the injected secret tokens/keys.
     - `redact_text` property test verifying bearer tokens, RTMP stream keys,
       and secret query parameters across arbitrary casing and URL-encoding
       never survive redaction.

Validation: `just ci` runs every new `klaw` and `proptest` test in under a few
seconds (`proptest` default case counts, deterministic seeds on failure),
`cargo deny --locked check licenses bans sources` passes, and `just render-sw`
passes.

## Required

- [live-controller-and-export-fixes](/quest/m0/live-controller-and-export-fixes.md) - settles `LiveController` `Session::Local`, `State::Connecting`, `GoLive`-during-`Ending`, and terminal error retention semantics modeled here
- [scene-contract-and-invalidation-fixes](/quest/m0/scene-contract-and-invalidation-fixes.md) - fixes `Crop::then`, `Crop::covering`, `Item::resize`, and `Draft` invariant bugs verified by `proptest` here
- [egress-stall-and-proven-cleanup](/quest/m0/egress-stall-and-proven-cleanup.md) - settles `moq-egress` `Update::Catalog` stall refresh and bounded `proven` secret-hash invariants modeled here
- [audio-starvation-and-room-flake](/quest/m0/audio-starvation-and-room-flake.md) - removes the `guests.rs` `#[cfg(test)]` 1-second renewal clamp verified on `kio::clock::Manual` here
- [boundary-and-web-serving-fixes](/quest/m0/boundary-and-web-serving-fixes.md) - makes `redact_text` case-insensitive for bearer tokens and secret query keys tested here
