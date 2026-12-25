# [S] Editor leftovers

## Goal

Exports refuse leftover settings, renames never inherit another show's screen
grant, the Wayland Screen card works at once, and the inspector's close button
and Interact are always reachable.

## Plan

Five small fixes from
[#368](https://github.com/moq-dev/studio/issues/368) (items 3, 4, and 5) and
[#366](https://github.com/moq-dev/studio/issues/366) (items 2 and 3):

- **Refuse leftover settings on export** (`#368` item 3): `show::export`
  (`rs/moq-studio/src/show.rs:579-589`) checks only that `to` does not collide
  with the source show's own `files(path)` (`.toml`, `.history.toml`,
  `.stream.toml`). Also refuse when the destination already has a leftover
  `stream::path(to)` (`.stream.toml`) sidecar so an exported copy never
  inherits another show's stream settings.
- **Wayland Screen card works immediately** (`#368` item 4): `devices::find`
  (`rs/moq-studio/src/devices.rs`) awaits cameras before returning picker
  entries, and Quick Start (`rs/moq-studio/src/ui/start.rs`, `card_line` and
  `quick_add`) shows "Looking…" until `self.devices.listing` resolves.
  `rs/moq-studio/src/ui/add.rs:390-396` already bypasses the listing when
  `self.devices.system()` is true; do the same on Quick Start's Screen card so
  it offers `devices::picker(Source::PickedDisplay)` immediately.
- **Clear destination grants on rename, export, and new-show creation** (`#368` item 5):
  `Grants::rename` (`rs/moq-scene/src/grant.rs:88-96`) returns early when the
  source show has no grants, leaving any stale entry at `to` intact so a
  renamed show can inherit a deleted show's screen grant. Remove any existing
  entry for `to` unconditionally and write the table back when `to` had one,
  and also clear stale destination grants in `show::export` and new-show
  creation (`new_path`) so no newly created or exported show at a deleted
  show's path can inherit its Wayland restore token.
- **Interact reachable while locked** (`#366` item 2): **Interact**
  (`LayerAction::Interact`) is offered only in the selected layer's on-canvas
  toolbar (`rs/moq-studio/src/ui/build.rs:1487-1495`), which is hidden while
  locked, even though `rs/moq-studio/src/ui/build.rs:259-280` already forwards
  input to a page while locked. Offer **Interact** in `layer_menu`
  (`rs/moq-studio/src/ui/build.rs:1291`, used by the layer row menu in
  `rs/moq-studio/src/ui/layers.rs:199`) when `menu.web` is true.
- **Inspector close button never overlapped** (`#366` item 3): the inspector
  close button (`×`) is drawn in a fixed 24 px box before `horizontal_wrapped`
  tabs (`rs/moq-studio/src/ui/inspector.rs:74-92`, tabs at
  `rs/moq-studio/src/ui/shell.rs:1974`), and `tab_text` (`shell.rs:1998`)
  calls `kit::caps_galley(..., None)` with no width limit before
  `allocate_exact_size`, so reserving `×`'s width alone still lets a long
  single-line source name extend over and capture `×`'s click. Reserve the
  close button's width before laying out the tabs AND bound/truncate each tab
  label to the remaining width via `kit::caps_galley`'s `width` argument so
  `×` is always clickable.

Note: `#368` items 1 and 2 were dropped during triage because
[Drop niche UI pages](/quest/m0/prune/drop-niche-ui-pages.md) deletes
multiview and [Simplify show storage](/quest/m0/prune/simplify-show-storage.md)
deletes `earlier` rename tracking.

## Closes

- [#368](https://github.com/moq-dev/studio/issues/368)

## Related

- [Swapping a layer's source fits the new picture](/quest/m0/ux/swap-source-fit.md) - covers item 1 of [#366](https://github.com/moq-dev/studio/issues/366) and owns closing it; items 2 and 3 are handled here
