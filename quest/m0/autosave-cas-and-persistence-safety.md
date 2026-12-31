# [S] Fix autosave CAS external-deletion bug, shutdown clobber, and MediaRoot exclusions

## Goal

Fix verified persistence and confinement bugs in `rs/moq-studio`'s atomic file
writer (`autosave.rs`), destination store (`destinations.rs`,
`destinations/store.rs`), and `ShowDoc` / `MediaRoot` setup (`engine/program.rs`),
with targeted regression tests for each defect.

Non-goals: `LiveController` video/relay shutdown refactoring (handled in
[live-lifecycle-and-shutdown-hardening](/quest/m0/live-lifecycle-and-shutdown-hardening.md)),
HTTP/WS guest/API changes (handled in
[api-guests-security-and-lifecycle](/quest/m0/api-guests-security-and-lifecycle.md)),
or stateful `Store`/`autosave` `proptest` expansion (sequenced into `m1` in
[api-egress-and-web-verification-proofs](/quest/m1/api-egress-and-web-verification-proofs.md)
per the settled `m0`/`m1` split).

## Plan

Decided 2026-12-31 (`Orchestrator:` bug-hunt `/quest-plan`): isolate the
persistence, CAS conflict detection, and `MediaRoot` credential-exclusion fixes
into one crisp `[S]` quest in `m0` with targeted regression tests, while
keeping broad `Store`/`autosave` property testing in `m1` (rejected: burying
`autosave.rs` and `destinations/store.rs` inside a broader engine or API
quest).

### Verified defects to fix

1. **Conditional CAS writes silently resurrect externally deleted files (`rs/moq-studio/src/autosave.rs:72-76, 106-122`, `rs/moq-studio/src/destinations/store.rs:95-103`)**:
   - Under `Over::Only(held) | Over::Private(held)`, when `read(&path)?`
     returns `Ok(None)`, `autosave::write` runs `file.persist_noclobber(&path)`
     without checking `held.is_none()`. If an operator deletes
     `show.destinations.toml` externally (e.g. to revoke credentials) while the
     mixer holds `saved = Some(old)`, the next destination mutation silently
     recreates the deleted file with stale in-memory secrets instead of failing
     closed with `DestinationError::External`. The same TOCTOU affects
     `write_file_if_unchanged` on `show.toml`.
   - Require `held.is_none()` on the `None` branch (returning `Ok(None)` when
     `held.is_some()`), remove the redundant second `read(&path)?` at lines
     119-121, and short-circuit `write_new` (`Over::Only(None)`) when the
     target already exists *before* opening for write or creating/fsyncing a
     temp file (also fixing the `PermissionDenied` startup crash on read-only
     `0o444` `public/<kid>.jwk` files at `guests.rs:214`).
2. **`Program::drop()` after shutdown panic clobbers externally modified `show.toml` (`rs/moq-studio/src/engine/program.rs:88-115, 706-707, 1796-1848`)**:
   - `ShowDoc::flush_autosave()` keeps `self.dirty = true` when
     `self.autosave` is `Some` (so shutdown can retry edits whose earlier write
     failed). After `shutdown_lifecycle()` takes `self.doc.autosave`, any panic
     during shutdown drain causes `Program::drop()` to invoke
     `shutdown_lifecycle()` again and enter `flush_autosave()`'s `else` branch
     — calling unconditional `autosave::write_file` and overwriting an
     externally edited `show.toml`.
   - Delete the unconditional `else` fallback in `flush_autosave()` (never
     fall back to unconditional `autosave::write_file` after `autosave` has
     been torn down). Preserve the retry invariant: `self.dirty` may clear
     *only* once `last_saved` equals the requested bytes — never at queue time
     — so if disk/I/O failures exhaust `autosave_worker`'s bounded retries and
     space later frees up, shutdown `flush_autosave()` still re-queues and
     saves the final edit.
3. **`Program::new` omits default `destinations.toml` from `MediaRoot` exclusions (`rs/moq-studio/src/engine/program.rs:410-432, 501-505`)**:
   - When an embedder constructs `Launch` with `scene_path = Some(...)` and
     `destinations = None`, `MediaRoot::new` (line 431) runs before
     `destinations::default_path(scene)` is computed (line 503), leaving
     `<scene>.destinations.toml` unexcluded inside `MediaRoot`.
   - Resolve the effective destination store path before building `MediaRoot`
     so it is always excluded.
4. **WHIP `PATCH` cannot set a destination URL to its own origin root path (`rs/moq-studio/src/destinations.rs:196-200`, `rs/moq-studio/src/destinations/store.rs:163`)**:
   - `File::apply` coalesces omitted `patch.url` to `saved.url` before calling
     `typed()`, which treats `saved.url == url` as unchanged (`secret: None`),
     silently discarding an explicit patch from `https://a.example/whip/old` to
     `https://a.example/`.
   - Track explicitly supplied `patch.url` separately from omitted `patch.url`
     so patching to the origin root updates cleanly.

### Verification

- Targeted regression tests for:
  - `write_file_if_unchanged` and `write_private` returning `Ok(false)` /
    `DestinationError::External` when the file is externally deleted while
    `expected = Some(...)`,
  - `write_new` succeeding without fsync/error on a read-only (`0o444`)
    existing file,
  - `ShowDoc::flush_autosave` & `autosave_worker`: (a) panic during shutdown
    does not clobber an externally edited `show.toml`, and (b) writes failing
    past the worker's retry budget, recovering, and then shutting down still
    save the final edit,
  - `MediaRoot` excluding default `destinations.toml` when
    `Launch.destinations` is `None`,
  - WHIP `PATCH` updating a destination URL to its own origin root path.

Validation: `just ci` passes cleanly.

## Related

- [Fix LiveController video flush race, shutdown leaks, and render-loop bugs](/quest/m0/live-lifecycle-and-shutdown-hardening.md) - sibling engine quest touching other parts of `engine/program.rs`
- [Harden control API limits, secret redaction, and guest lifecycle invariants](/quest/m0/api-guests-security-and-lifecycle.md) - sibling quest for guest sidecar checks and API error mapping
- [Add klaw, proptest, and fast-check verification suites for API, egress, store, and web](/quest/m1/api-egress-and-web-verification-proofs.md) - `m1` stateful `Store` + `autosave` `proptest` suite
