# [S] Layers and the inspector stay put

## Goal

Editing layers never jumps the picture or garbles the list:

- The right-hand inspector is always shown. With nothing selected it says
  no layer is selected, so selecting, deleting, or clicking away never
  resizes the picture.
- The Layers column's rows have breathing room: padded, rounded rows whose
  name and subtitle sit inside them at any font size, as
  [`mock/overhaul.html`](/quest/m0/ux/mock/overhaul.html) draws them.
- Every layer can be hidden with its eye, a screen capture included, and
  hiding takes effect at once rather than shrinking the layer to nothing.

## Plan

Found trying Add on 2026-11-27 (maintainer, [Try Add](/quest/m1/try-add.md)).

Decided 2026-11-27 (maintainer, /quest-plan): ✅ the inspector is always
shown, with an empty state when nothing is selected (rejected: keeping it
contextual, which [moq-dev/studio#256](https://github.com/moq-dev/studio/pull/256)
built; overlaying it on the picture).

[moq-dev/studio#323](https://github.com/moq-dev/studio/pull/323) shows the
inspector always, pads the rows, and fixes an eye click that missed whenever
the row's lock appeared ahead of it (the widget's id shifted). A hidden layer
outside a slot already goes at once. What remains is a layer in a slot: hiding
it fades it out over the 400 ms slot reflow while the others close up
(`reflow` in `rs/moq-scene/src/compositor.rs`, tested by
`a_slot_closing_reflows_the_rest_with_a_glide`).

## Waiting

- Maintainer: Hiding a layer in a slot (Smart layout) fades it out over the 400 ms reflow while the other slots glide to close up; a layer outside a slot vanishes at once. Should a hidden slotted layer vanish at once too?
  - Vanish at once, others still glide (Recommended) - matches "hiding takes effect at once"; a guest leaving or a source going offline keeps its fade
  - Keep the fade - the slot reflow stays one smooth motion, as tested today
