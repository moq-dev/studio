# [S] Rework heavy/unaudited klaw models, prune tautological tests, and gate unshare portability

## Goal

Keep the high-signal verification from `#668`, `#669`, and `#662` while
reworking the heavy, unaudited, or broken test models and pruning tautological
tests and unnecessary test-only dependencies:

- `rs/moq-studio/src/engine/guests/test/model.rs` runs fast, deterministically,
  and with `.audit()` enabled — without spinning up an unused real QUIC
  `Relay`, ~122 tempdir/JWK disk writes, ~133 OS-thread libopus encoders, or a
  `yield_now()` spin-wait hook in `rs/moq-studio/src/feed.rs`.
- `rs/moq-studio/src/engine/outputs/test/model.rs` either explores real
  histories with properly reset shadow state or is replaced by concise scenario
  tests.
- `rs/moq-studio/src/api/test/property.rs::conditional_commands_are_atomic`
  runs on 1 `Engine` instead of 16 startups.
- Tautological Rust/JS tests (`ladder.rs::property`, `sharing/test.rs::geometry`,
  `engine/edit/test.rs` proptests, `previewRoute`, duplicate `Math.log10`
  loops, `bun test --isolate`, and `happy-dom` + 6 transitive npm deps) are
  pruned or tightened without losing `join/session.ts` or `producer/player.ts`
  unit coverage.
- `rs/moq-egress/tests/egress.rs::public_whip_checks_the_second_hop` no longer
  hard-fails on developer Linux hosts/containers where unprivileged
  `unshare -Urn` is disallowed, while still failing closed in CI so the WHIP
  second-hop SSRF check can never skip silently in the merge queue; and
  `api/test/room.rs` (`#662`) adds `MissedTickBehavior::Skip` to `tone()` and
  simplifies `Publisher`.

Non-goals: deleting genuinely high-value models and property tests from `#668`
and `#669` (`effect/test.rs`, `edit/property.rs`, `playout/property.rs`,
`text/property.rs`, `media/property.rs`, `record/model.rs`, `mix/model.rs`,
`source/model.rs`, `compositor/tests/targets/model.rs`, `api/test/stream.rs`,
`engine/tests/persistence.rs`, `moq-egress` redaction/stall tests, or JS
`geometry`/`state`/`target`/`link`/`layers`/`fields` property tests); slimming
`smokeShell`/`join.yml` (owned by
[slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md)).

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- ✅ **Rework heavy/unaudited `guests` & `outputs` `klaw` models + 16-engine
  property test; delete tautologies, `previewRoute`, `--isolate` (rewriting
  `media.test.ts` with constructor injection), & `happy-dom`; gate
  `unshare -Urn` cleanly on developer hosts while failing closed in CI**
  (rejected: keeping `happy-dom` and hard-failing `unshare -Urn` in default
  `test-rust`; only reworking `guests/test/model.rs`).

Implementation steps:

1. **Rework `rs/moq-studio/src/engine/guests/test/model.rs` & remove
   `feed.rs::exit_worker` spin-wait (`rs/moq-studio/src/feed.rs:383-393`)**:
   - Eliminate the unused real QUIC `Relay` (`Relay::start().await` at
     `model.rs:314`), `host_time()`, per-replay tempdir/JWK disk I/O, and
     real OS-thread libopus encoders during `klaw` exploration (test `Program`
     guest-glue transitions with a `Manual` clock and in-memory/stubbed feed
     lifecycle, or trim to focused `Program`-glue tests since
     `guests/property.rs` already proves `Room`+`Renewal` to depth 4 with
     `.audit()`).
   - Remove the `while !worker.is_finished() { std::thread::yield_now(); }`
     busy-wait hook from `rs/moq-studio/src/feed.rs:383-393`.
   - Re-enable `.audit()` on the `klaw::history` test so every `klaw` model in
     the repo is audited for determinism.
2. **Fix or replace `rs/moq-studio/src/engine/outputs/test/model.rs` (`#668`)**:
   - Either fix the shadow state (`failed_video`, `failed_audio`, `expect_new`
     at `model.rs:106-151`) so it resets on `Retry`/recovery and explores real
     branching histories beyond the hardcoded 27-path tree, or replace the
     235-line pseudo-model with concise scenario tests in `outputs/test.rs`.
3. **Tighten Rust property & E2E helper tests (`#668`, `#669`, `#662`)**:
   - `rs/moq-studio/src/api/test/property.rs:146-306`: convert
     `conditional_commands_are_atomic` from an 8-case `proptest!` (16 `Engine`
     startups just to randomize a string `salt`) into a single deterministic
     `#[tokio::test]` exercising all 12 conditional HTTP/WS routes + stale
     revision deltas (`1`, `42`, `u64::MAX`) on 1 `Engine`.
   - `rs/moq-studio/src/engine/edit/test.rs:61-159`: replace
     `audio_policy_and_source_replacement` with a table test that explicitly
     covers `NaN`, `±Infinity`, `±1.001`, `±1.0`, `0.0`; drop the `proptest!`
     wrapper on `structural_drafts`.
   - Delete `rs/moq-studio/src/ladder.rs:268-293` (`mod property` copy-pasting
     `target()`'s loop).
   - Fix or delete `rs/moq-studio/src/sharing/test.rs:81-98` (`geometry`: drop
     the tautological `encode.at(fps)` check and replace the brittle `f64`
     oracle with exact integer invariants including evenness before saturation).
   - `rs/moq-studio/src/api/test/room.rs:19-65`: add `MissedTickBehavior::Skip`
     to `tone()` (matching `publish_video()`) and simplify `Publisher` so it
     does not spawn 4 extra Tokio runtimes unnecessarily. (Note: once upstream
     [moq-dev/moq#15160](https://github.com/moq-dev/moq/issues/15160) exposes
     `moq_audio::decode::Stats::concealed`, `OpusBlock`'s ~200-line 20 ms
     spacing heuristic + self-tests can also be deleted in a follow-up.)
4. **Prune JS tautologies, `previewRoute`, `--isolate`, and `happy-dom`
   (`js/studio/`, `bun.lock`)**:
   - Inline and delete exported `previewRoute` in
     `js/studio/src/producer/preview.ts:43-46, 97` and its 3-line test in
     `preview.test.ts:158-162`.
   - Delete `mixed units and linear gain round-trip` in
     `js/studio/src/producer/state.test.ts:257-267` and the `fast-check`
     `gainSlider(sliderGain(...))` loop in
     `js/studio/src/producer/layers.test.ts:31-38` (keeping at most a 2-line
     `QUIET -> 0` boundary check).
   - Rewrite `js/studio/src/media.test.ts` to inject fake constructors/factories
     instead of calling `mock.module(...)` — preserving the real unit coverage
     for `join/session.ts` (renewed guest token forwarding, return-feed
     generation) and `producer/player.ts` (decoder failure JPEG fallback) while
     allowing `--isolate` to be removed from `js/studio/package.json:13`
     (`"test": "bun test"`).
   - Remove `happy-dom` from `js/studio/package.json` and `bun.lock` (dropping
     the 6 transitive npm packages); replace `js/studio/src/producer/dom.test.ts`
     by testing `keyed` reconciliation against a minimal lightweight fake DOM
     node (or cover `host`/`inspector` in `smoke.ts`).
5. **Gate `moq-egress` `unshare -Urn` WHIP second-hop test cleanly on developer
   hosts while failing closed in CI
   (`rs/moq-egress/tests/egress.rs:953-1038`, `flake.nix`, `CONTRIBUTING.md`)**:
   - Keep the SSRF coverage (and keep the `[::ffff:127.0.0.1]` test always
     running). On developer machines where unprivileged `unshare -Urn` is
     refused (`EPERM`/AppArmor userns restriction), allow a clean skip with a
     clear diagnostic — **never in CI**: when `CI` is set (such as the Linux
     merge queue / GitHub Actions), fail closed if `unshare -Urn` cannot run so
     the WHIP second-hop SSRF check can never be silently skipped in the gate.
     Keep `flake.nix` and `CONTRIBUTING.md` in sync.
6. **Verification**: Run `just ci` (`_check-js`, `_test-js`, `rust-test`,
   `render-sw`, `rust-wire`).

## Related

- [moq-dev/moq#15160](https://github.com/moq-dev/moq/issues/15160) - upstream `moq_audio::decode::Stats::concealed` counter to eventually replace `room.rs`'s `OpusBlock` heuristic
- [slim-browser-smoke-shell-and-harness](/quest/m1/slim-browser-smoke-shell-and-harness.md) - sibling `m1` smoke infra cleanup
- [fix-studio-guests-api-and-lifecycle-regressions](/quest/m0/fix-studio-guests-api-and-lifecycle-regressions.md) - sibling `m0` `feed.rs` / `guests.rs` production fixes
- [fix-web-fields-and-fold-micro-modules](/quest/m0/fix-web-fields-and-fold-micro-modules.md) - sibling `js/studio` production fixes
