# [M] Confine local media and web paths and bound still-image decoding

## Goal

Prevent `PUT /api/v1/sources/{name}`, `show.toml`, and `--web-dir` static
serving from reading arbitrary host files, escaping roots via symlinks or
`..`, hanging/OOMing workers on special files or decompression bombs, or
exposing co-located credential files (`*.destinations.toml`, `room.jwk`,
`.moq-studio/`, `--tls-key`).

Non-goals: adding a media upload HTTP endpoint, changing MoQ broadcast path
validation (owned by
[scene-validated-value-types](/quest/m0/anti-misuse/scene-validated-value-types.md)),
or restricting local `--recordings` output paths beyond startup validation.

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **Unconfined media/image file reads**: `rs/moq-studio/src/engine.rs:1201-1207`
  defaults `source_dir` to `scene_path.parent()` and otherwise to
  `PathBuf::from(".")` (the entire working directory).
  `rs/moq-scene/src/source.rs:727,735` calls `self.context.dir.join(path)`.
  In Rust, `Path::join` discards `dir` for any absolute path and follows `..`
  and symlinks anywhere on the host. Even within `scene_path.parent()`,
  `doc/deployment.md:40-47` co-locates `show.toml`, `show.destinations.toml`,
  `key.pem`, and `.moq-studio/room.jwk` in `/etc/moq-studio/`.
- **Dead `Collection::root`**: `rs/moq-scene/src/collection.rs:176-182`
  rewrites relative paths into absolute paths and has zero callers outside its
  own unit test (`collection.rs:1281`).
- **Unbounded still-image reads and decodes**: `rs/moq-scene/src/source.rs:1079-1091`
  calls `std::fs::read(path)` with no `metadata.is_file()` check and no byte
  cap (so `/dev/zero`, a FIFO, or a multi-GiB file hangs or OOMs a Tokio
  blocking thread, unlike `media.rs:94-96` which checks `is_file()` and caps
  startup reads at 64 MiB). `source::decode` also uses `image`'s default
  512 MiB allocation limit for both local stills and untrusted MoQ broadcast
  stills (`follow_still`, `source.rs:797`).
- **Symlink escape in `--web-dir` and `check_private`**:
  `rs/moq-studio/src/api.rs:1497-1522` (`web_file`) checks only string
  `part == ".."` without canonicalizing against `--web-dir`, checking
  `is_file()`, rejecting `\`, or sending `X-Content-Type-Options: nosniff`.
  `rs/moq-studio/src/destinations/store.rs:203-216` (`check_private`) checks
  only `path.parent().canonicalize()`—missing a symlink whose target
  `autosave::resolve` writes inside `--web-dir`—and `rs/moq-studio/src/main.rs:50-54`
  never checks `--tls-key` against `--web-dir`.

Decided 2026-12-28 (afk, /quest-afk):

- **Relative-only `AssetPath` (breaking):** ✅ introduce a validated
  `AssetPath` newtype in `moq-scene` for `Source::Image { path }` and
  `Source::Media { path }` rejecting empty paths, absolute paths, `..`
  components, Windows drive/root prefixes, and NUL/control characters at
  parse/deserialize time, and delete unused `Collection::root` (rejected:
  allowing absolute paths in `show.toml` while forbidding them in the HTTP API,
  which breaks `show.toml` autosave round-trips and leaves `show.toml`
  non-portable).
- **Confined `MediaRoot` & explicit `--media-dir` (breaking):** ✅ add
  `--media-dir DIR` to `moq-studio` (defaulting to `scene_path.parent()` when
  `--scene` is set, and `None`—refusing local `image`/`media` reads—when
  neither `--media-dir` nor `--scene` is set, rather than exposing CWD `"."`);
  replace `source::Context.dir: PathBuf` with `media_root: Option<MediaRoot>`
  that resolves `root.join(asset_path)`, canonicalizes, requires
  `starts_with(canonical_root)` and `metadata.is_file()`, and refuses a set of
  excluded private paths (`--destinations`, `--room-key`, `.moq-studio/`,
  `--tls-key`) even when co-located with `show.toml` (rejected: defaulting to
  `"."` without `--scene`; syntactic-only checks that allow symlink escapes).
- **Still-image caps without breaking GPU limit tests:** ✅ in `source::image`,
  require `metadata.is_file()` and cap file length at `32 MiB` before reading
  (using bounded `Read::take`, avoiding TOCTOU file growth); in
  `source::decode` (shared by `image` and network `follow_still`), configure
  `image::Limits` with `max_alloc = Some(256 * 1024 * 1024)` (256 MiB—one full
  8192×8192 RGBA texture, so ordinary 24 MP camera/phone photos and the
  existing `compositor::tests` `limit + 1 × 1` GPU texture-limit test continue
  to load while decompression bombs above 256 MiB are rejected) (rejected:
  leaving `image`'s 512 MiB default, a 64 MiB cap that rejects 24 MP JPEGs, or
  hardcoding a 16384px width cap that breaks the GPU limit test).
- **Static web & private-file hardening:** ✅ canonicalize `web_file` targets
  against `--web-dir` (requiring `starts_with` and `is_file()`, rejecting `\`,
  setting `X-Content-Type-Options: nosniff`), resolve symlinks via
  `autosave::resolve` inside `destinations::check_private`, and check
  `--tls-key` with `check_private` at startup (rejected: string-only `..`
  validation).

Implementation steps:

1. **Add `AssetPath` and `MediaRoot` in `rs/moq-scene` (`collection.rs`, `source.rs`, `lib.rs`)**:
   - Define `AssetPath` (wrapping `PathBuf` with `TryFrom<PathBuf>` /
     `FromStr` / `Serialize` / validated `Deserialize`) rejecting `RootDir`,
     `Prefix`, `ParentDir`, NUL, and ASCII control chars, dropping harmless
     `Component::CurDir` segments (so `./assets/logo.png` normalizes to
     `assets/logo.png`), and rejecting paths that are empty after normalization
     (such as `""` or `"."`).
   - Use `AssetPath` in `Source::Image { path }` and `Source::Media { path }`;
     delete `Collection::root`.
   - Define `source::MediaRoot` holding a canonicalized root directory plus an
     optional list of excluded paths/prefixes, with `resolve(&self, path: &AssetPath) -> Result<PathBuf, Error>`
     that checks canonical containment (`starts_with(&self.root)`), verifies no
     excluded path/prefix matches, and returns `Error::Unsupported` /
     `Error::Invalid` on escape or missing root.
   - Replace `source::Context.dir: PathBuf` with
     `pub media_root: Option<MediaRoot>` and resolve through it in
     `Driver::produce` for both `Source::Image` and `Source::Media` (failing
     closed when `media_root` is `None`).
   - In `source::image`, open the file handle, check `file.metadata()?.is_file()`
     and `len <= MAX_IMAGE_BYTES` (32 MiB), and read via
     `file.take(MAX_IMAGE_BYTES + 1)` refusing overflow.
   - In `source::decode`, decode via `image::ImageReader` with
     `Limits::default()` tightened to `max_alloc = Some(256 * 1024 * 1024)`.
   - Update existing tests (including `rs/moq-scene/src/compositor.rs:2658`
     changing `studio._dir.path().join("wide.png")` to `"wide.png"`).
2. **Wire `--media-dir` and harden `web_file` / `check_private` in `rs/moq-studio` (`main.rs`, `engine.rs`, `api.rs`, `destinations/store.rs`)**:
   - Add `--media-dir DIR` to `main.rs` and `Launch::media_dir: Option<PathBuf>`
     (replacing `source_dir`). Default to `scene_path.parent()` when `--scene`
     is given—treating an empty parent (`Some("")` for a bare filename such as
     `--scene show.toml`) as `Path::new(".")`, matching
     `destinations::check_private`—or `None` when neither `--media-dir` nor
     `--scene` is set.
   - Pass excluded private paths (`destinations`, `room_key`, `.moq-studio`,
     `tls_key`) into `MediaRoot` so co-located secrets in `/etc/moq-studio/`
     can never be probed through `Source::Image` or `Source::Media`.
   - In `destinations::check_private`, check both the literal parent directory
     and the parent of `autosave::resolve(path)` against `--web-dir`. Call
     `check_private` for `--tls-key` in `main.rs`.
   - In `api.rs:web_file`, reject `\`, canonicalize the resolved path and
     `--web-dir`, require `canonical.starts_with(&canonical_root)` and
     `tokio::fs::metadata(&canonical).await?.is_file()`, and include
     `X-Content-Type-Options: nosniff` on static responses.
3. **Tests and documentation**:
   - Add unit and integration tests covering: rejected absolute/`..`/control/`.`
     `AssetPath`s (and `./assets/logo.png` normalizing cleanly) in TOML and
     `PUT /api/v1/sources/{name}`; bare `--scene show.toml` resolving its
     default media root to `.`; symlink escape out of `--media-dir`; co-located
     secret exclusion (`show.destinations.toml`, `room.jwk`, `key.pem`);
     refusing local files when neither `--media-dir` nor `--scene` is set;
     non-regular/oversized image files and oversized broadcast stills
     (`follow_still`); symlink escape out of `--web-dir`; symlink destination
     into `--web-dir` caught by `check_private`; and `--tls-key` inside
     `--web-dir` rejected at startup.
   - Update `README.md`, `doc/scene-file.md` (removing "unless absolute"), and
     `doc/deployment.md` (documenting `--media-dir` and confinement).

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - removes `clip.rs` and `file.rs`, which previously constructed absolute `Source::Image`/`Media` paths
- [scene-validated-value-types](/quest/m0/anti-misuse/scene-validated-value-types.md) - validates `BroadcastPath` on `Source::Broadcast`
