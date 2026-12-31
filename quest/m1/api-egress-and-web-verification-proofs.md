# [M] Add klaw, proptest, and fast-check verification suites for API, egress, store, and web

## Goal

Expand mechanical verification across the control plane, guest lifecycle,
destination persistence, `moq-egress`, and `js/studio` with exhaustive `klaw`
models (Guest+Program audio/revision/feed lifecycle, WS event stream + command
ack settlement), `proptest` suites (`moq-egress`, `destinations::Store` +
`autosave`, full API CAS matrix), and `fast-check` property + module unit tests
in `js/studio`.

Non-goals: fixing acute `m0` runtime/security bugs (handled in the `m0`
hardening quests) or Chromium Playwright smoke tests (tracked in
[browser-smoke-deploy-gate](/quest/m1/browser-smoke-deploy-gate.md) and
[browser-moq-preview-smoke](/quest/m1/browser-moq-preview-smoke.md)).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): sequence brand-new
`klaw` models, `proptest` suites, and broad `fast-check` expansion into `m1`
per the settled `m0`/`m1` verification boundary in `quest/m0/README.md` and
`quest/m1/README.md`, keeping `m0` focused on shipping verified headless bug
fixes (rejected: bundling broad verification suites into `m0`).

### Rust `klaw` models & `proptest` suites (`rs/moq-studio`, `rs/moq-egress`)

1. **`klaw` model: Guest + Program audio/revision/feed lifecycle (`rs/moq-studio/src/guests/`)**:
   - Model `{Invite, Camera(bool), Screen(bool), Take, Cut, Remove, DeleteSource, RenewTick, FeedExit, PublishError, Restart}`
     against `Room` + `Renewals` + `Feeds` + `live_heard` / `show.revision`,
     proving `live_heard` <-> `show.revision` sync, revoked-guest non-injection,
     re-invite source reconciliation for already-online shares, and prompt
     feed/renewal recovery.
2. **`klaw` model: WebSocket event stream & command ack settlement (`rs/moq-studio/src/api.rs`)**:
   - Interleave durable edits, ops-only edits, `live_heard` transitions, no-op
     commands, and slow-client skips, proving monotonic revision delivery and
     exact ack settlement.
3. **`proptest`: `destinations::Store` + `autosave` (`rs/moq-studio/src/destinations/`, `autosave.rs`)**:
   - Arbitrary sequences of `Add`/`Update`/`Remove` interleaved with external
     file edits, external deletions, and permission changes; assert CAS never
     clobbers modified or deleted files, `Store::load` round-trips, Unix
     permissions remain `0o600`, and secrets never leak in
     `Debug`/`Display`/`Status` JSON.
4. **`proptest`: full API CAS matrix (`rs/moq-studio/src/api/test/property.rs`)**:
   - Cover all 11 conditional HTTP routes & WS commands for `expected_revision`
     (match -> 200 & rev+1, stale -> 409 & unchanged), reject
     `expected_revision` on non-conditional ops, and verify `redact_text`
     across arbitrary credential shapes.
5. **`proptest` & WHIP policy tests (`rs/moq-egress/`)**:
   - Add `proptest` dev-dependency to `moq-egress` covering `Endpoint`
     parsing/canonicalization/redaction (zero raw or percent-decoded secret
     leakage), `Backoff::delay` (no panic across full `Duration` range), and
     `Progress::sample` (zero false stalls on silence+resume).
   - Add end-to-end WHIP `DialPolicy::public()` integration tests covering
     IPv6-mapped (`[::ffff:127.0.0.1]`), redirect-to-loopback, and private ICE
     candidates.

### TypeScript `fast-check` & module unit tests (`js/studio/`)

- Expand `fast-check` beyond `producer/geometry.test.ts`:
  - `producer/geometry.test.ts`: extend `trim()`/`recrop()` to arbitrary valid
    non-zero initial `Crop` (`left + right < 1`, `top + bottom < 1`) and
    `1 <= side <= 4000`.
  - `producer/state.test.ts`: `reduce()` monotonicity & out-of-order
    `state`/`ops`/`tick` merge, `milliseconds()`, `drawn()` cycle safety,
    `withFilter()`, `unique()`, `decibels()`/`gain()` round-trips.
  - `producer/target.test.ts` & `join/link.test.ts`: URL/token round-trips,
    RFC 9110 `tchar` fuzzing, and origin/token isolation.
  - `producer/layers` & `fields`: drag-reorder index math and color/gain
    round-trips.
- Add unit tests for currently untested modules: `producer/player.ts`,
  `join/session.ts`, `producer/keys.ts`, `producer/dom.ts` (`keyed`
  reconciliation), `producer/inspector.ts`, and `producer/host.ts`.

Validation: `just ci` passes cleanly.

## Related

- [Harden control API limits, secret redaction, and guest lifecycle invariants](/quest/m0/api-guests-security-and-lifecycle.md) - `m0` API and guest bug fixes
- [Fix autosave CAS external-deletion bug, shutdown clobber, and MediaRoot exclusions](/quest/m0/autosave-cas-and-persistence-safety.md) - `m0` persistence bug fixes
- [Fix moq-egress stall, catalog/WHIP bugs, redaction, and klaw model parity](/quest/m0/egress-reliability-and-model-parity.md) - `m0` egress bug fixes
- [Fix web studio listener leaks, Delay/Preview/Mixer crashes, and UI bugs](/quest/m0/web-studio-bug-fixes.md) - `m0` web studio bug fixes
