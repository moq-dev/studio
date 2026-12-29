# [M] Make moq-scene leaf value types valid by construction

## Goal

Make invalid `Canvas`, `BroadcastPath`, `Transition`, `Rect`, `Crop`, `Shape`,
`Filter`, `Audio`, `Text`, zero-dimension `Item::resize`, forged `Scene`/`Item`
IDs, and blank/control-character names unrepresentable or fail-closed at
construction and deserialization time in `moq-scene`, eliminating runtime
panics and credential leaks into `show.toml`.

Non-goals: encapsulating `Collection`'s cross-field graph invariants and
automatic versioning (owned by
[collection-encapsulation-and-versioning](/quest/m0/anti-misuse/collection-encapsulation-and-versioning.md)),
confining `Source::Image`/`Source::Media` filesystem paths (owned by
[media-and-web-path-confinement](/quest/m0/anti-misuse/media-and-web-path-confinement.md)),
or changing how `state-telemetry-and-id-edits` handles ephemeral `heard` state.

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **`Canvas::framerate()` panics**: `rs/moq-scene/src/collection.rs:409-436`
  exposes `pub width`, `pub height`, `pub framerate`, and implements
  `Canvas::framerate()` as
  `moq_video::FrameRate::new(self.framerate, 1).expect("validated canvas framerate")`,
  panicking on `framerate == 0` and allowing odd or zero dimensions until
  `Collection::validate()` or `Compositor::fit()`.
- **Unvalidated `Source::Broadcast { path: String }`**:
  `rs/moq-scene/src/collection.rs:1138` and `292-310` never validate
  `Broadcast.path`. Empty strings, `..` segments, control characters, and full
  relay URLs containing `?jwt=...` credentials pass `Collection::validate()`
  and persist into `show.toml`, violating `VISION.md`'s credential-free
  `show.toml` guarantee and forcing `rs/moq-studio/src/api.rs:820-828` to carry
  a `redact_source` workaround.
- **Unbounded `Transition` duration**: `Collection::validate()`
  (`rs/moq-scene/src/collection.rs:270-367`) never validates `self.transition`,
  so `duration = "100000years"` or `Duration::MAX` passes validation, overflows
  `duration.as_secs_f32()`, and locks `Compositor` in an endless transition.
- **Unvalidated numeric/text leaf types and `Sources::sync` panics**: `Rect`,
  `Crop`, `Shape`, `Filter`, `Audio`, and `Text`
  (`collection.rs:775-1230`, `text.rs:44-105`) expose raw `pub` fields
  accepting `NaN`, `Infinity`, negative sizes/gains/radii, `pan` outside
  `-1..=1`, `delay > MAX_DELAY`, and oversized/unsupported text.
  `Sources::sync` (`rs/moq-scene/src/source.rs:377`) explicitly warns it panics
  on unvalidated `gain`, `pan`, or `delay`.
- **Zero-division in `Item::resize` and ID aliasing on `Clone`**:
  `Item::resize(&mut self, was: (u32, u32), is: (u32, u32))`
  (`collection.rs:757-770`) divides by `was.0` / `was.1`, silently poisoning
  `rect` with `NaN`/`Inf` on zero dimensions. `Scene` and `Item`
  (`collection.rs:545, 659`) expose `pub id` and copy `id` on `Clone` despite
  `Collection::validate` warning that copying without a fresh identity is a
  bug (`collection.rs:278, 288`). Scene and source names reject only
  `is_empty()`, permitting `"   "` and control characters.

Decided 2026-12-28 (afk, /quest-afk):

- **Valid-by-construction `Canvas` and leaf types (breaking):** ✅ encapsulate
  `Canvas` (`Canvas::new(width, height, framerate) -> Result<Self, Error>`,
  getters `width()`, `height()`, `framerate()`, `size()`, `#[serde(try_from)]`)
  so `Canvas::framerate()` is infallible; validate `Rect`, `Crop`, `Shape`,
  `Filter`, `Audio`, and `Text` on construction and `Deserialize` (private
  fields or validated constructors/setters + `#[serde(try_from)]`, preserving
  existing valid TOML/JSON schemas) so invalid values fail at parse/construct
  time rather than inside `Sources::sync` or shaders. Keep `Audio` bounds
  (`gain >= 0 && finite`, `pan in -1..=1`, `delay <= MAX_DELAY`) orthogonal to
  how `state-telemetry-and-id-edits` refactors `heard` (rejected: leaving raw
  public fields and relying on `Collection::validate()`).
- **`BroadcastPath` and bounded `Transition` (breaking):** ✅ replace
  `Source::Broadcast { path: String }` with `BroadcastPath` wrapping a
  non-empty `moq_net::Path` and rejecting URL schemes (`://`), `?`, `#`, `..`,
  empty segments, and control characters, and delete `redact_source` from
  `rs/moq-studio/src/api.rs`; cap `Transition` duration at
  `MAX_TRANSITION` (`60s`) on construct/deserialize and replace
  `Transition::duration_mut` with fallible `with_duration` (rejected: runtime
  redaction band-aids and unbounded durations).
- **Non-zero `Item::resize`, read-only IDs, and strict names (breaking):** ✅
  change `Item::resize` to accept `(NonZeroU32, NonZeroU32)` dimensions; make
  `Scene.id` / `Item.id` private with `id(&self)` getters and explicit
  `Scene::duplicate(&self, name)` / `Item::duplicate(&self)` methods that mint
  fresh IDs; reject blank (whitespace-only) and ASCII control-character scene
  and source names in `Collection::validate` (rejected: keeping zero-prone
  `u32` resize args and public mutable IDs).

Implementation steps:

1. **Harden `Canvas`, `BroadcastPath`, and `Transition` (`rs/moq-scene/src/collection.rs`, `lib.rs`)**:
   - Make `Canvas` fields private, add `Canvas::new(width, height, framerate) -> Result<Self, Error>`,
     getters (`width()`, `height()`, `framerate()`, `size()`), `Default`
     (1920×1080@30), and `#[serde(try_from = "RawCanvas")]`.
   - Define `BroadcastPath` (`FromStr`, `TryFrom<String>`, `Display`,
     `AsRef<str>`, `as_path(&self) -> &moq_net::Path`, `Serialize`, validated
     `Deserialize`) rejecting empty strings, `://`, `?`, `#`, any `.` or `..`
     segment, any control character (`c.is_control()`), and any string
     rejected by `moq_net::Path::new` (do not rely on `moq_net::Path::new`
     alone, which does not reject `.`/`..` or control chars). Use it in
     `Source::Broadcast { path }`.
   - Add `pub const MAX_TRANSITION: Duration = Duration::from_secs(60);`,
     validate `Transition` duration on construction and `Deserialize`, and
     replace `Transition::duration_mut` with fallible
     `Transition::with_duration(self, duration: Duration) -> Result<Self, Error>`.
2. **Validate `Rect`, `Crop`, `Shape`, `Filter`, `Audio`, and `Text` on construct/deserialize (`collection.rs`, `text.rs`)**:
   - Provide validated constructors/builders and `#[serde(try_from = ...)]`
     deserializers for `Rect`, `Crop`, `Shape`, `Filter`, `Audio`, and `Text`
     (preserving exact TOML/JSON field names, defaults, and
     `#[serde(deny_unknown_fields)]`).
   - Validate `Text::layout()` on construction, setters, and `Deserialize` so
     `Text::bounds(&self) -> (NonZeroU32, NonZeroU32)` becomes infallible and
     `Source::Text` can never hold unrenderable glyphs or oversized bounds.
   - Ensure `Crop::then` and `Crop::covering` preserve invariants, and update
     `Sources::sync` (`rs/moq-scene/src/source.rs`) so its panic-on-invalid-audio
     caveat is gone.
3. **Harden `Item::resize`, IDs, and names (`collection.rs`, `edit.rs`)**:
   - Change `Item::resize` to take `(NonZeroU32, NonZeroU32)` for `was` and
     `is` (updating `Draft::set_text` to convert `Text::bounds()`'s non-zero
     dimensions).
   - Make `Scene.id` and `Item.id` private with `pub fn id(&self) -> SceneId` /
     `Id` and add `Scene::duplicate(&self, name)` / `Item::duplicate(&self)`
     minting fresh IDs (keeping `Clone` for edits/undo of the same identity).
   - Reject `name.trim().is_empty()` and
     `name.chars().any(char::is_control)` for scene names and source names.
4. **Update `rs/moq-studio` and tests/docs**:
   - Update call sites across `rs/moq-scene` and `rs/moq-studio` for the new
     constructors/getters, and delete `redact_source` in
     `rs/moq-studio/src/api.rs` (since `BroadcastPath` cannot hold URLs or
     query credentials).
   - Add unit tests verifying parse/construct rejection of invalid `Canvas`,
     URL/empty/`..`/`.`/control-char `BroadcastPath`s, >60 s `Transition`,
     NaN/out-of-range `Rect`/`Crop`/`Shape`/`Filter`/`Audio`, invalid `Text`,
     blank/control names, and fresh IDs from `duplicate()`.
   - Update `doc/scene-file.md` (documenting the 60 s transition cap, strict
     broadcast paths, and non-blank names).

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [collection-encapsulation-and-versioning](/quest/m0/anti-misuse/collection-encapsulation-and-versioning.md) - builds full `Collection` encapsulation and automatic versioning on top
- [media-and-web-path-confinement](/quest/m0/anti-misuse/media-and-web-path-confinement.md) - adds validated `AssetPath` on `Source::Image` and `Source::Media`
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - deletes `Collection::video`, `clip.rs`, and `file.rs`
- [state-telemetry-and-id-edits](/quest/m0/state-telemetry-and-id-edits.md) - refactors `heard` routing and ID-addressed `Change`s
