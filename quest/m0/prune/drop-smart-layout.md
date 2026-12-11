# [M] Delete Keep out of the way, Slots, Roles, and Auto-reflow

## Goal

**Keep out of the way** (GPU salience auto-dodging), **Slots**, **Roles**,
slot **Auto-reflow** glides, and guest `auto` slot placement are completely
removed from `moq-scene` and `moq-studio`. Every layer is placed directly by
its `rect`.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan):
- ✅ Delete Keep out of the way (`place.rs`, `ui/keep.rs`, 2.5k LOC) (rejected:
  keeping it).
- ✅ Delete Slots, Roles, and Auto-reflow (`arrange.rs`, `glide.rs`, `ui/slots.rs`,
  1.4k LOC) completely (rejected: keeping them; replacing with one-click layout
  presets).

Details:
- Delete `rs/moq-scene/src/place.rs`, `rs/moq-scene/src/place.wgsl`,
  `rs/moq-studio/src/ui/keep.rs`, `rs/moq-scene/src/arrange.rs`, and
  `rs/moq-studio/src/ui/slots.rs`. Delete slot reflow state from
  `rs/moq-scene/src/glide.rs` (keeping `pair`/`stack`/`mixed` used by `Move`
  transitions if [Trim visual FX](/quest/m0/prune/trim-scene-fx.md) has not
  landed yet, or deleting `glide.rs` whole once it has).
- Remove `Source::Role`, layer `slot`, `keep_clear`, `auto`, scene
  `arrangement`, and portrait slot `arrangement` from `collection.rs`,
  `edit.rs`, `compositor.rs`, and `format.rs`.
- Remove `guests_appear` auto-placement from `guests.rs`, `stream.rs`, and
  Settings > Guests, plus `Mod::Layout`.
- Update `README.md`, `rs/moq-studio/src/shots.rs`, and tests.
