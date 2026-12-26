# [M] Collapse dual stream settings forms and mirrored CLI override structs into one StreamEditor and layered config

## Goal

`<show>.stream.toml` settings have one layered config representation in
`rs/moq-studio/src/stream.rs` (deriving effective values and CLI override state
without a mirrored ten-boolean `Overridden` struct, while keeping token
override flags non-blocking outside `Layered<T>`) and one unified
`StreamEditor` in the UI that coordinates every `<show>.stream.toml` writer
(Settings > Destinations, Settings > Guests, Settings > Recording folder, and
the Go Live popover), deleting the duplicated `Form` / `GuestForm` /
`Edits<N>` hand-indexed field-tracking machinery and cross-form save
reconciliation while preserving per-pane saving and existing auto-save UX.

Non-goals: changing the `<show>.stream.toml` TOML schema, changing CLI flag
names or validation rules (owned by
[Fix CLI flag contradictions, upfront validation, and help clarity](/quest/m0/onboarding/cli-flags-and-help-cleanup.md)),
or changing user-visible auto-save UX in Settings.

## Plan

Decided 2026-12-26 (structural simplification audit):

- ✅ Replace `Overridden`'s mirrored non-token booleans with
  `pub struct Layered<T> { pub value: T, pub overridden: bool }` returned by
  `Stream` accessors, keeping relay and failover token CLI-override checks as
  non-blocking boolean methods (`relay_token_overridden()`,
  `failover_token_overridden()`) outside `Layered<T>` so UI draws never block
  on the OS credential store (rejected: reading keyring tokens to populate
  `Layered<Option<String>>`, or retaining ten hand-mirrored booleans on
  `Overridden`).
- ✅ Collapse `Form`, `GuestForm`, `Edits<N>`, and `Going`/`move_recordings`'s
  separate save plumbing into one `StreamEditor` with a single `SaveState`
  exclusion slot, per-pane save scoping (so an invalid Guest field never blocks
  saving Destinations), and two-set dirty/in-flight field tracking (so a failed
  save retains unsaved edits and edits typed during a save survive completion),
  preserving existing auto-save-on-blur UX (rejected: switching to a manual
  Save button or combining Destinations and Guests into one all-or-nothing
  write).

Why this matters (verified in code, including after
[Simplify show storage](/quest/m0/prune/simplify-show-storage.md) removes
multi-studio merge):

- `rs/moq-studio/src/stream.rs:70-185, 410-460` mirrors every stream setting
  across three flat structs (`Saved`, `Flags`, and `Overridden` with ten
  hand-maintained booleans), hand-written `flags.x.or(saved.x)` accessors, and
  manual field-by-field merging in `Stream::guests_with`. Adding any new stream
  setting (such as RTMP/WHIP destinations) requires keeping all parallel
  structs and accessors in sync.
- `rs/moq-studio/src/ui/live.rs:1765-1960` (`Form`) and
  `rs/moq-studio/src/ui/settings.rs:88-340` (`GuestForm`) duplicate the exact
  same hand-indexed dirty-tracking state machine (`Edits<6>` with integer
  indices `RELAY..FAILOVER_TOKEN` and a 6-tuple `Shown` vs `Edits<4>` with
  `GUEST_FIELDS` and a 4-tuple `GuestShown`, plus mirrored `base`, `tried`,
  `take`, `settle`, `landed`, and `undone` methods) originally built around
  multi-studio merge.
- Four separate callers write `<show>.stream.toml` through `Saving::start`:
  Destinations (`ui/live.rs:1215-1231`), Guests (`ui/live.rs:1232-1239`), the
  Go Live popover (`ui/live.rs:84-105`), and Settings > Recording folder
  (`ui/settings.rs:1349-1364`), manually coordinating through `Panels::saving`
  and `refuse_overlap` plus cross-form `landed(after, own)` callbacks.

Implementation steps:

1. **Replace `Overridden` and duplicated flag-merge getters with `Layered<T>` (`rs/moq-studio/src/stream.rs`)**:
   - Introduce `pub struct Layered<T> { pub value: T, pub overridden: bool }`
     on `stream.rs` with small constructors from `(&Flags, &Saved)` so every
     non-secret stream and guest setting (`relay`, `failover`, `broadcast`,
     `on_demand`, `recordings`, `room`, `room_key`, `join_page`,
     `guest_expiry`) computes its effective value and whether a CLI flag locked
     it in one place.
   - Keep relay and failover token overrides as plain non-blocking boolean
     queries on `Stream` (`relay_token_overridden()`,
     `failover_token_overridden()`), never reading the OS credential store on
     the UI draw path (`rs/moq-studio/src/stream.rs:526-545`,
     `rs/moq-studio/src/ui/live.rs:1365-1375`).
   - Delete `struct Overridden` and consolidate `Stream::guests_with` /
     `Stream::overridden` so adding a new `Saved`/`Flags` field requires no
     mirrored override struct.
2. **Unify all `<show>.stream.toml` forms and writers under `StreamEditor` (`rs/moq-studio/src/ui/live.rs`, `rs/moq-studio/src/ui/settings.rs`, `rs/moq-studio/src/ui.rs`)**:
   - Replace `live::Form`, `settings::GuestForm`, `Edits<N>`, manual integer
     field indices (`0..5`, `GUEST_FIELDS`), and tuple snapshots (`Shown`,
     `GuestShown`) with a single `StreamEditor` holding:
     - One typed draft of editable string/duration/bool fields covering both
       Destinations and Guests (plus pending token edits/forgets per relay),
     - Two-set named-field tracking (matching today's `held` + `sent`
       semantics without integer indices): `dirty` tracks every field holding
       an unsaved edit (with a per-field edit generation counter), and
       `in_flight` records the subset and generations carried by the active
       save. On **success**, clear from `dirty` only fields whose generation
       still matches `in_flight` (so edits typed mid-save survive and trigger a
       follow-up save). On **failure**, clear `in_flight` while keeping those
       fields in `dirty` (so `settle` never overwrites the user's text,
       `publish_unsaved` still blocks Go Live, and closing still reports the
       unsaved edit) and record the failed payload per pane so auto-save does
       not spin on the same error; clear that failed payload on the next edit
       to the pane, whenever any other save lands (matching `landed` clearing
       `tried` at `ui/live.rs:1180-1191` and `ui/settings.rs:326-337` so a
       refused guest room retries automatically once the relay is fixed), or
       when the user clicks the Guests "Try saving again" button
       (`ui/settings.rs:1327-1332`).
     - Per-pane save scoping and failure state inside the shared editor:
       Destinations saves overlay only dirty Destinations fields + relay tokens
       onto `stream.saved()`, and Guests saves overlay only dirty Guests fields
       onto `stream.saved()`, so an unfinished or invalid guest room (such as a
       room without a room key, `rs/moq-studio/src/guests.rs:141-145`) never
       blocks saving a valid relay edit in Destinations.
     - One shared `SaveState` (`Idle` vs `Saving(Saving)`) governing all four
       writers — Destinations, Guests, Go Live popover, and Settings >
       Recording's `move_recordings` (`ui/settings.rs:1349-1364`) — so no two
       writes can race over the same `stream::Saved` snapshot, and `settle`
       updates every non-dirty field directly in one place after any save lands
       (deleting cross-form `landed(..., own)` reconciliation).
   - Keep existing user-visible behavior: auto-save on blur/debounce, immediate
     `flush_settings` on close/leave, per-pane validation feedback, and
     blocking Go Live while an edited destination is invalid or unsaved.
3. **Tests**:
   - Port existing `live.rs` and `settings.rs` form tests onto `StreamEditor`
     and add tests explicitly covering:
     - a refused/failed save keeping typed fields dirty (not reverted by
       `settle`, `publish_unsaved` still blocking Go Live, and `flush_settings`
       failing until fixed), and clearing its failed-payload suppression when
       another pane's save lands or the retry button is pressed (e.g., fixing
       the relay lets a previously refused guest room save automatically),
     - a valid Destinations relay edit saving cleanly while Guests holds an
       unfinished/invalid room without a key,
     - edits typed while a save is in flight surviving completion and triggering
       a second save,
     - Settings > Recording folder save refusing overlap while a Destinations
       or Guests save is in flight,
     - CLI flag overrides locking fields via `Layered<T>` and token override
       flags disabling token inputs without touching the credential store.

Validation: `just ci` and `just render-sw` pass with all stream-settings and
UI form tests green.

## Required

- [Simplify show storage: drop history persistence, folder locks, external reload, and multi-studio merge](/quest/m0/prune/simplify-show-storage.md) - removes multi-studio `stream::merge`, `Slot`, and `Refused` from `stream.rs`, `ui/live.rs`, and `ui/settings.rs` first
- [Fix CLI flag contradictions, upfront validation, and help clarity](/quest/m0/onboarding/cli-flags-and-help-cleanup.md) - finalizes tri-state `--on-demand` and failover-token fields on `stream::Flags` before unifying layered overrides

## Related

- [Direct RTMP(S) and WHIP destinations](/quest/m0/destinations.md) - adds new destination settings onto the unified `StreamEditor` and `Layered<T>` model without replicating a fifth mirrored struct
