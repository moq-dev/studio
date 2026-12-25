# [S] Swapping a layer's source fits the new picture

## Goal

Swapping a layer's source fits the new picture inside the old box once its
size is known, and resets the crop.

## Plan

Settled decision (maintainer): ✅ fit the new picture inside the old box once
its size is known and reset the crop (rejected: keep the existing box and
stretch on swap).

- `Asked::Swap` (`rs/moq-studio/src/ui/inspector.rs:137-144,370`) currently
  replaces only `source` and `auto`, keeping the old `rect` and `crop`. That
  stretches differently shaped pictures (a portrait phone, 4:3 capture card,
  or window) into the previous layer's box and carries over an unrelated crop.
- Build on [A new layer takes its picture's own shape](/quest/m0/ux/source-size.md)
  (open PR [moq-dev/studio#337](https://github.com/moq-dev/studio/pull/337))
  to fit the swapped source inside the old box once its size is known (either
  immediately when known or on the first frame) and reset `crop` to the full
  frame.
- Items 2 and 3 of [#366](https://github.com/moq-dev/studio/issues/366) live
  in [Editor leftovers](/quest/m0/ux/editor-leftovers.md), which is unblocked
  and ready before this quest.

## Required

- [A new layer takes its picture's own shape](/quest/m0/ux/source-size.md) - provides the first-frame sizing mechanism used to fit the swapped picture

## Closes

- [#366](https://github.com/moq-dev/studio/issues/366)

## Related

- [Editor leftovers](/quest/m0/ux/editor-leftovers.md) - covers #366 items 2 and 3 (locked Interact and inspector close button)
