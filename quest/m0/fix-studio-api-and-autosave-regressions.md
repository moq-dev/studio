# [S] Fix studio control API redaction/status/queries and autosave churn

## Goal

Fix the control API and file-persistence regressions introduced in
`rs/moq-studio` during `#653`, `#657`, and `#672`:

- Control API redaction stops censoring ordinary diagnostic phrases such as
  `"H.264 basic profile unsupported"` while keeping credential masking intact.
- Stopped-engine destination requests return `500` (`internal`), matching guest
  routes and `doc/api.md`, and unexpected query parameters (including bare
  trailing `?`) are rejected consistently across command, read, and upgrade
  routes.
- `ShowDoc::flush_autosave` stops re-serializing the entire `Collection` to
  TOML on every `Take`/`Cut`/`SetOffAir`, and externally modified read-only
  `destinations.toml` files report `DestinationError::External` rather than
  `PermissionDenied`.

Non-goals: guest retry storms, `Feed::drop`, audio worker, thumbnails, and
`LiveController` `klaw` invariants (owned by
[fix-studio-runtime-and-live-invariants](/quest/m0/fix-studio-runtime-and-live-invariants.md)),
splitting `api.rs`, or changing the control API's public JSON schema beyond
accurate status/error consistency.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` 35-hour audit; split from
runtime stability in the 2027-01-01 vision audit so both land in parallel):

- **Control API redaction, stopped-engine status, and query consistency
  (`rs/moq-studio/src/api.rs`, `README.md`, `doc/api.md`)**:
  - Fix `redact_text` / `auth_scheme` (`api.rs:1451-1540`) without weakening
    credential masking: keep `Bearer`/`Basic` masking on by default (preserving
    existing required tests at `api/test.rs:689` (`bEaReR three`) and `:706`
    (`"Bearer": secret`) and `doc/api.md:242-244`) and exempt only a narrow,
    explicit set of harmless diagnostic phrases such as `basic profile` so
    errors like `"H.264 basic profile unsupported"` remain readable while
    word-shaped secrets like `rejected Bearer hunter` stay redacted.
  - Check `error.chain()` for `crate::engine::ProgramStopped` in
    `ApiError::destination` (`api.rs:2125-2142`) so destination routes return
    `500 internal` when the mixer stops, matching `ApiError::guest` and
    `doc/api.md:57`.
  - Tighten `reject_query` (`api.rs:542-550`) and route query checks
    (`api.rs:164-196, 334`): reject bare trailing `?` consistently (matching
    `/api/v1/moq`), make the error message accurate when a caller passes
    non-`expected_revision` query params (e.g. `?foo=bar`), and reject
    unexpected query parameters on all read/upgrade routes that accept none
    (`/state`, `/ws`, `/preview`, `/preview/frame`, `/scenes/{id}/frame`,
    `/sources/{id}/frame`, `/health`). Update `README.md` and `doc/api.md` in
    lockstep.
  - Clean up minor `api.rs` sloppiness from `#653`: open once in `web_file`
    (`api.rs:1985-1995`) and read `handle.metadata().await` instead of calling
    `tokio::fs::metadata` twice before opening; look up preview tickets once in
    `moq_handler` (`api.rs:444-470`); remove remaining `.to_string()`
    round-trips in `ws_command` (`api.rs:942-996`).
- **Autosave dirty tracking & CAS pre-check (`rs/moq-studio/src/engine/program.rs`,
  `rs/moq-studio/src/autosave.rs`)**:
  - Stop `ShowDoc::flush_autosave` (`program.rs:1901-1922`) from serializing
    `Collection::to_toml()` on every `Take`/`Cut`/`SetOffAir` when the durable
    document has not changed since the last queued/completed save (track
    document version/revision against last queued and last saved bytes while
    keeping shutdown re-checks intact on failed retries).
  - In `autosave::write_private` (`autosave.rs:77-118`), compare current file
    contents against `held` before opening `&path` with `write(true)` so
    `Store::changed` reports `DestinationError::External` instead of
    `PermissionDenied` on an externally modified `0o444` `destinations.toml`.
- **Verification**: Add deterministic tests covering `"H.264 basic profile"`
  non-redaction alongside secret redaction, stopped-engine `500` on destination
  routes, bare `?` and read/upgrade query rejection, `ShowDoc::flush_autosave`
  skipping re-serialization on scene cuts, and `0o444` external
  `destinations.toml` CAS. Run `just ci`.

## Related

- [fix-studio-runtime-and-live-invariants](/quest/m0/fix-studio-runtime-and-live-invariants.md) - sibling `m0` runtime stability and `klaw` invariant fixes in `moq-studio`
- [fix-egress-stall-redaction-and-model-parity](/quest/m0/fix-egress-stall-redaction-and-model-parity.md) - sibling `m0` redaction fixes in `moq-egress`
