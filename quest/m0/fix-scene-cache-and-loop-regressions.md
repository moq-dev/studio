# [S] Fix moq-scene raster cache eviction/reuse, dead generation API, and zero-duration replay

## Goal

Fix the GPU cache regressions, dead public API, and wasted zero-duration replay
left in `rs/moq-scene` by `#655` and `#656`:

- Cutting between scenes with blurred/effect layers reuses pooled GPU rasters
  instead of allocating duplicate textures.
- Completely static scenes keep their cached effect rasters alive across idle
  frames instead of aging them out every 30 frames, while still retiring
  genuinely orphaned scratch textures.
- Dead `Compositor::generation()` and its backing `drawn: u64` field are
  deleted.
- Zero-duration looping clips do not wastefully demux a discarded replay pass.

Non-goals: uneven-interleave media track pacing and sparse-track cache
reclamation (owned by
[pace-uneven-media-tracks](/quest/m0/media-quality/pace-uneven-media-tracks.md)),
or `moq-studio` benchmark/exporter changes.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit):

- **Release stale `prepared` leases before drawing (`rs/moq-scene/src/compositor.rs:655-688`)**:
  - Move `self.retain_prepared(collection)` ahead of `pass.draw(...)` (after
    `self.layers` is updated at line 657) so `Weak` leases from the previous
    scene are dropped before `Effects::acquire` runs and pooled rasters of the
    same bucket size are reused on scene cuts.
- **Stop aging out active cached rasters on static idle frames (`rs/moq-scene/src/effect.rs:1014-1023`)**:
  - Preserve pooled rasters that are still referenced by live `prepared_cache`
    leases (`Arc::weak_count(&raster.lease) > 0` or explicitly retained by an
    active scene) so static scenes do not re-blur every 30 frames, while
    **continuing to age out and evict genuinely orphaned scratch textures**
    after `RASTER_IDLE_FRAMES` even when `commands.is_empty()` (preserving the
    `"unused rasters retire"` invariant at
    `rs/moq-scene/src/compositor/tests/targets.rs:68`).
- **Delete dead `Compositor::generation()` (`rs/moq-scene/src/compositor.rs:75, 391-393`)**:
  - Remove `pub fn generation(&self) -> u64` and `drawn: u64` (zero production
    callers in `rs/`) and update any tests / `compositor/tests/targets/model.rs`
    assertions to check observable rendering behavior (`SubmissionCounter` /
    `Effects::written`) directly.
- **Avoid wasted 0-duration replay (`rs/moq-scene/src/source.rs:1230-1231, 1465-1469`)**:
  - Avoid unconditionally calling `clip.input.replay().await` before knowing
    whether a single-moment / zero-duration clip will hold (`end <= begin`), so
    a held still clip does not reopen and demux the media file only to discard
    it. Keep on-time loop handoff (`begin == previous end`) intact — do not
    reset `begin` inside `playout::WRITE_LEAD` since `play_clip` intentionally
    returns at `end - WRITE_LEAD`.
- **Verification**: Add deterministic unit/GPU-noop tests verifying: (1) cutting
  from blurred Scene A to blurred Scene B reuses the existing raster pool slot
  without growing `pool.len()`, (2) 60 idle frames on a static blurred scene do
  not evict or re-blur its cached raster while an orphaned blur raster from a
  cut-away scene still retires after `RASTER_IDLE_FRAMES`, and (3) a 0-duration
  looping clip does not trigger a wasted `input.replay()`. Run `just ci`
  (including `render-sw`).

## Related

- [pace-uneven-media-tracks](/quest/m0/media-quality/pace-uneven-media-tracks.md) - replaces `#656`'s `media.rs` `Progress::min()` sparse-track reclamation alongside uneven-interleave pacing
- [fix-studio-guests-api-and-lifecycle-regressions](/quest/m0/fix-studio-guests-api-and-lifecycle-regressions.md) - sibling `m0` regression fixes in `moq-studio`
