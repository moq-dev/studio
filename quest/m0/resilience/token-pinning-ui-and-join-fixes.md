# [S] Pin primary connect token to initial relay and fix UI/join-page regressions

## Goal

Close the verified P1 token-leak, UI-selection, Quick Start retry, and guest
join-page regressions from `#483`, `#486`, `#547`, `#500`, and `#456`: pin
`--connect-token` / `MOQ_CONNECT_TOKEN` to the startup relay, select newly added
layers by `ItemId` and cancel layer-row drags/drop offers on undo or scene
switch, make Quick Start retries responsive and bounded, and fix the guest join
page's `Group.Consumer` leak, resubscribe recovery, and unwired error banners.

Non-goals: unifying `Form` / `GuestForm` / `Overridden` (owned by
[Collapse dual stream settings forms and mirrored CLI override structs](/quest/m0/simplify/unified-stream-settings-and-overrides.md))
or centralizing all ephemeral fields into `TransientUi` (owned by
[Centralize transient UI state behind a generation-reset TransientUi](/quest/m0/dev-quality/transient-ui-reset.md)).

## Plan

Decided 2026-12-27 (maintainer delegated all decisions during `/quest-plan`,
explicitly authorizing breaking changes):
✅ pin `--connect-token` / `MOQ_CONNECT_TOKEN` strictly to the primary relay in
effect at startup (matching `#483`'s `MOQ_FAILOVER_TOKEN` rule: if no relay is
configured at startup, the override applies to none rather than binding to the
first relay later typed in Settings, so a startup secret can never leak to an
unintended relay) and update `README.md` to document this (rejected: pinning to
the first relay typed later; deferring behind `unified-stream-settings`); and
✅ fix active `#486`/`#547`/`#500` P1 bugs now rather than deferring them
behind `transient-ui-reset`.

Implementation steps:

1. **Pin `--connect-token` / `MOQ_CONNECT_TOKEN` to initial relay (`rs/moq-studio/src/stream.rs`, `README.md`)**:
   - Mirror `initial_failover` / `failover_tokens()` (`stream.rs:286-291`) with
     `initial_relay: Arc<OnceLock<Option<Url>>>` and `relay_tokens()` so
     editing the Relay URL in Settings or switching to another show never sends
     a CLI/env primary token to a different relay or overrides that relay's own
     keyring credential. Update `README.md` beside the `MOQ_FAILOVER_TOKEN`
     note to state that `--connect-token` / `MOQ_CONNECT_TOKEN` applies only to
     the primary relay in effect at startup.
2. **Fix `#486` identity & drag regressions (`rs/moq-studio/src/ui/add.rs`, `rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/ui/drop.rs`)**:
   - Update `Panels::added()` (`ui/add.rs:539-550`) to take the newly minted
     `Option<Picked>` / `ItemId` rather than scanning `items_by_id().rev().find(|item| item.source == name)`
     (which selects the wrong layer on duplicate sources and overwrites
     `add_layer()`'s exact `Picked`).
   - Clear `self.moving` alongside `self.drag` in `undo()` and `redo()`
     (`ui.rs:1258-1277`, addressing the unresolved `#486` review thread), and
     clear `Panels::offer` (`ui/drop.rs:863-905`) when the edited scene
     changes.
   - Fix the contradictory `layer_menu` Remove tooltip (`ui/build.rs:1168`) to
     match `remove_layer()` (prunes unused non-broadcast sources).
3. **Fix `#547` Quick Start retry feedback & thread spam (`rs/moq-studio/src/ui/start.rs`, `rs/moq-studio/src/ui.rs`, `rs/moq-studio/src/devices.rs`)**:
   - In `retry_popover` (`start.rs:161-198`), clear `self.devices.listing` (or
     call `renew()`), close the popover on `"Try again"`, guard
     `Devices::refresh()` so clicking while a `"devices"` probe is already in
     flight does not spawn unbounded concurrent OS threads, and remove the dead
     failed-card click handler (`start.rs:229-232`).
   - Guard Wayland detection (`devices.rs:239`, `ui/start.rs`) against empty
     `WAYLAND_DISPLAY=""` (and match winit 0.30's `WAYLAND_DISPLAY` /
     `WAYLAND_SOCKET` check; do **not** read removed `WINIT_UNIX_BACKEND`).
4. **Fix `#500` guest join-page leaks & error wiring (`js/join/src/renew.ts`, `js/join/src/index.ts`)**:
   - Always call `group.close()` in a `finally` block inside `renew.ts:94-115`
     so every renewal releases its `@moq/net` `Group.Consumer`.
   - Wrap initial `broadcast.track(TRACK).subscribe()` (`renew.ts:59`) in the
     recovery loop and keep backing off if `recover()`'s resubscribe throws
     while `request.active.peek() === broadcast`.
   - Wire `Renew.follow`'s `onError` and `show.broadcast.out.error` into the
     page error banner in `js/join/src/index.ts`, and hide `#error` when
     clicking `#leave`.
5. **Fix minor `Autosave` / failover telemetry polish (`rs/moq-studio/src/autosave.rs`, `rs/moq-studio/src/health.rs`)**:
   - In `autosave.rs:210-235`, when `written.unsynced` is true and file
     contents are unchanged, retry only `sync(&dir)` instead of rewriting a
     new temp file and renaming `show.toml` every second.
   - In `health.rs:283` (`Sampler::sample`), report the worst/bottleneck
     connected relay's uplink stats when failover is active so a congested
     failover throttling `Allocator::lowest` is visible in Health instead of
     masked by primary's clean metrics.
   - Assert `Verdict::Unhealthy` explicitly in the `#512` render-error health
     test (`health.rs:843-846`).
6. **Validation**:
   - Add unit/Vitest tests for `--connect-token` isolation across relay edit &
     show switch, duplicate-source layer selection by `ItemId`, `undo`/`redo`
     clearing layer-row drag, Quick Start retry deduplicating probe threads,
     and `renew.ts` closing every `Group.Consumer` + retrying resubscribe
     throws.
   - `just ci` passes.

## Related

- [Collapse dual stream settings forms and mirrored CLI override structs](/quest/m0/simplify/unified-stream-settings-and-overrides.md) - follows up with `Layered<T>` and unified `StreamEditor`
- [Centralize transient UI state behind a generation-reset TransientUi](/quest/m0/dev-quality/transient-ui-reset.md) - generalizes `TransientUi` generation resets
