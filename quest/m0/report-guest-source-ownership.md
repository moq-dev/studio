# [S] Report authoritative guest source ownership in control API state

## Goal

Expose server-computed guest source ownership in the control API state snapshot
so `js/studio` stops guessing guest ownership and icons by broadcast path
suffix, immediately hides revoked guest sources from every picker and audio
control without hiding unrelated broadcasts that share a suffix (such as
`backup/Grace/camera.hang`), and tracks guest presence accurately even when
multiple sources point to the same guest broadcast.

Non-goals: removing revoked guests' source definitions from `show.toml` (they
stay saved so mute settings and re-invites persist; deleting a removed guest's
saved source definition remains API-only via `DELETE /api/v1/sources/{name}`
rather than adding new guest-card cleanup controls), weakening server-side
`Room::check_revoked` (which remains the authoritative enforcement gate),
introducing opaque server-issued source IDs or per-source guest revision
checks, or adding ownership data to `OpsState` / `WsOps`.

## Plan

Settled 2027-01-01 (`Orchestrator:`):

- ✅ **Expose `guest_sources: BTreeMap<String, GuestSource>` on durable
  `ShowState` / `ApiState` (always serialized as `{}` when empty or when no
  `--room` is configured)**: each entry maps a source name in
  `collection.sources` to `{ "guest": "<name>", "kind": "camera" | "screen" }`,
  computed via `Room::guest_of` (`rs/moq-studio/src/guests.rs:854`).
  - Keeping `guest_sources` on durable `ShowState` preserves strict `revision`
    vs `ops_revision` decoupling (`room.path` is immutable for the mixer
    process, so ownership depends solely on durable `collection.sources`),
    avoids spurious `ops_revision` bumps on source edits/undo/redo, prevents
    out-of-order `state`/`ops` delivery from desynchronizing ownership from
    `collection.sources`, and covers saved-only guests absent from
    `Renewal::roster()`.
  - Always serializing `{}` (no `skip_serializing_if`) matches `ApiState`'s
    existing map fields (`sources`, `guests`, `peak_audio_levels` in
    `rs/moq-studio/src/api.rs:1224-1242`) and `js/studio/src/contract.ts:174`'s
    fixed-key state check.
- Rejected:
  - *Nesting `sources` inside `OpsState.guests`*: couples durable
    `collection.sources` edits to `ops_revision`, risks stale source names
    across out-of-order `state`/`ops` frames, and omits saved-only guests
    absent from `Renewal::roster()`.
  - *Sending the room path to TypeScript for client-side matching*: duplicates
    `moq_net::Path` prefix and escape rules
    (`rs/moq-studio/src/guests.rs:105-115,861-867`) and invites drift.
  - *Server-issued opaque per-guest source IDs and per-source guest revision
    checks*: over-engineered for name-keyed credential-free `show.toml`;
    `Room::check_revoked` is already authoritative and `?expected_revision=`
    CAS already guards concurrent edits.

Public API impact: additive top-level `guest_sources` object field on
`ApiState` (`GET /api/v1/state`, mutating HTTP command responses, and WebSocket
`"type":"state"` frames). Keep Rust, TypeScript, contract tests, and docs in
lockstep per `AGENTS.md`.

Implementation steps:

1. **Expose server-computed ownership (`rs/moq-studio/src/guests.rs`)**:
   - Promote `Kind` (`guests.rs:84-89`) to `pub enum Kind` with
     `#[serde(rename_all = "snake_case")]` (`"camera" | "screen"`) and add
     `#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)] pub struct GuestSource { pub guest: String, pub kind: Kind }`.
   - Add `pub fn source_owners(&self, collection: &Collection) -> BTreeMap<String, GuestSource>`
     on `Room`, delegating directly to `self.guest_of(source)` (`guests.rs:854`)
     so `source_owners`, `check_revoked` (`guests.rs:775-795`), `sources_of`,
     `voices`, and `known` share one authority.
2. **Thread `guest_sources` through `ShowState` and `ApiState`
   (`rs/moq-studio/src/engine.rs`, `rs/moq-studio/src/engine/program.rs`,
   `rs/moq-studio/src/api.rs`)**:
   - Add `pub guest_sources: BTreeMap<String, crate::guests::GuestSource>` to
     `ShowState` (`engine.rs:154-161`), initialized to `BTreeMap::new()` in
     `initial_show` (`engine.rs:198-207`).
   - In `Program::publish_with_ops` (`engine/program.rs:1830-1850`), populate
     `guest_sources` inside `if durable_changed` via
     `self.guests.as_ref().map(|g| g.room.source_owners(&self.doc.collection)).unwrap_or_default()`.
     (`Program::new` calls `actor.changed()`, bumping `revision` from `0` to
     `1` before `Engine::start` returns, so initial snapshots include
     `guest_sources`.)
   - Add `pub guest_sources: BTreeMap<String, crate::guests::GuestSource>` to
     `ApiState` (`api.rs:1224-1242`) and copy `show.guest_sources.clone()` in
     `ApiState::from_snapshot` (`api.rs:1245-1272`). Leave `WsOps` and `WsTick`
     unchanged.
3. **Delete path-suffix guessing in `js/studio`
   (`js/studio/src/producer/state.ts`, `add.ts`, `layers.ts`, `inspector.ts`,
   `fake.ts`, `js/studio/src/api.ts`)**:
   - In `state.ts`: add `export interface GuestSource { guest: string; kind: "camera" | "screen"; }`,
     add `guest_sources: Record<string, GuestSource>` to `Show`, and copy
     `guest_sources: next.guest_sources` in `reduce`'s `acceptDurable` branch
     (`state.ts:276-288`) while keeping it intact across `"ops"` updates.
   - Replace `guestSources(show, guest)` (`state.ts:377-383`) to read
     `show.guest_sources` instead of matching `/${guest}/${kind}.hang`
     (preferring the canonical name `guest` / `${guest} screen` when multiple
     sources point to the same guest broadcast, falling back to the first
     matching entry).
   - Add `export function revokedSource(show: Show, name: string): boolean`
     (`const owner = show.guest_sources[name]; return Boolean(owner && show.guests[owner.guest]?.removed);`),
     matching `Room::check_revoked` 1-to-1.
   - Update `presence(show, name)` (`state.ts:402-409`) to check every source
     in `show.guest_sources` owned by `name` (not only one source per kind) so
     alias sources pointing to a guest's broadcast also mark the guest `"air"`.
   - Filter `!revokedSource(show, name)` in Add menu `existingRows`
     (`add.ts:154-157`), Other sound `strays` (`layers.ts:97-105`), and
     Inspector `swap` (`inspector.ts:117-127`, retaining `source === name` if
     currently bound so `<select>` stays valid during a transient frame).
     Because `existingRows` holds the Add menu's `studio.forget` trash button,
     hiding revoked sources there intentionally leaves deletion of a removed
     guest's saved source definition API-only (`DELETE /api/v1/sources/{name}`)
     unless the guest is re-invited.
   - Update `sourceIcon` (`layers.ts:25-31`) to use `owner?: GuestSource`
     (`show?.guest_sources[name]`) instead of `endsWith("/camera.hang")` /
     `endsWith("/screen.hang")`, updating its callers in `layers.ts:179,224`
     and `add.ts:170` (making icons reactive when a source's path is edited
     into or out of the room).
   - Update `js/studio/src/producer/fake.ts` (`state()` and `Fake` source
     mutations) so fixtures keep `guest_sources` consistent with
     `collection.sources`.
4. **Tests, wire contract, and docs lockstep**:
   - Update `js/studio/src/contract.ts` (`contract.ts:144-180`) and
     `rs/moq-studio/src/api/test/contract.rs` to assert `guest_sources` on live
     snapshots (verifying a room broadcast is reported while a same-suffix
     broadcast outside the room such as `backup/Contract/camera.hang` is not).
   - Add Rust and TypeScript tests (`rs/moq-studio/src/guests/test.rs`,
     `rs/moq-studio/src/api/test/room.rs`, `js/studio/src/producer/state.test.ts`,
     and picker/icon tests for `add`, `layers`, `inspector`) covering:
     - guest removal and re-invite with the same name (revoked sources hidden
       immediately, restored on re-invite with incremented generation, source
       definitions preserved in `collection.sources`)
     - multiple sources pointing to one guest broadcast (all hidden when
       removed, any placed/heard marks `presence` `"air"`)
     - duplicate suffixes outside the room (`backup/Grace/camera.hang` stays
       selectable and keeps `"broadcast"` icon)
     - nested room paths (`show/guests`, owning `show/guests/Grace/camera.hang`
       and ignoring `guests/Grace/camera.hang`)
     - out-of-order `state` and `ops` delivery in `reduce`
     - editing a source path into and out of the room (updates `guest_sources`
       and `revision` without bumping `ops_revision`).
   - Update `doc/api.md` (`doc/api.md:223-244`) and `doc/guests.md`
     (`doc/guests.md:104-106`) to document `guest_sources` (and check
     `README.md` if any snapshot field list is added/changed).

Validation: `just ci` passes (including `just test-wire` and JS/Rust contract
tests).

## Closes

- [#666](https://github.com/moq-dev/studio/issues/666)
